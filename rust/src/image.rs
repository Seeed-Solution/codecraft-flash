//! Factory validation and deterministic parallel preparation of independent deflate streams.
use crate::error;
use crate::plan::{profile, Plan};
use anyhow::Context;
use anyhow::{ensure, Result};
use flate2::{write::ZlibEncoder, Compression};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::Path;

/// Read at most the declared size plus one byte, then validate before opening any UART.
pub fn load(path: &Path, plan: &Plan) -> Result<Vec<u8>> {
    let mut image = Vec::with_capacity(plan.size_bytes);
    std::fs::File::open(path)?
        .take(plan.size_bytes as u64 + 1)
        .read_to_end(&mut image)?;
    validate(&image, plan)?;
    Ok(image)
}
fn header(data: &[u8], offset: usize, chip: u16) -> bool {
    data.get(offset..)
        .is_some_and(|b| b.len() >= 24 && b[0] == 0xe9 && b[12..14] == chip.to_le_bytes())
}
/// 校验 ESP 镜像段表和 checksum。截断文件往往还留着 0xE9 头，只看头会误放行。
fn esp_image_complete(data: &[u8], chip: u16) -> bool {
    if !header(data, 0, chip) {
        return false;
    }
    let segments = data[1] as usize;
    if !(1..=16).contains(&segments) {
        return false;
    }
    let mut offset = 24usize;
    let mut checksum = 0xefu8;
    for _ in 0..segments {
        if offset + 8 > data.len() {
            return false;
        }
        let len = u32::from_le_bytes(data[offset + 4..offset + 8].try_into().unwrap()) as usize;
        offset += 8;
        if len > data.len().saturating_sub(offset) {
            return false;
        }
        for byte in &data[offset..offset + len] {
            checksum ^= *byte;
        }
        offset += len;
    }
    while offset % 16 != 15 {
        if offset >= data.len() {
            return false;
        }
        offset += 1;
    }
    if offset >= data.len() || data[offset] != checksum {
        return false;
    }
    offset += 1;
    // hash_appended=1 时尾部必须还有 32 字节 SHA-256，截断会在这里失败。
    if data[23] == 1 && offset + 32 > data.len() {
        return false;
    }
    true
}
// ESP-IDF extended header and esptool v5.7.0 cmds._verify_image_compatibility.
fn revision_matches(data: &[u8], offset: usize, chip: u16, revision: Option<u32>) -> bool {
    let Some(rev) = revision else { return true };
    let legacy = data[offset + 14] as u32;
    let min = u16::from_le_bytes([data[offset + 15], data[offset + 16]]) as u32;
    let max = u16::from_le_bytes([data[offset + 17], data[offset + 18]]) as u32;
    if max == 0 || (max == 65535 && min == 0 && legacy != 0) {
        let actual = if chip == 5 { rev % 100 } else { rev / 100 };
        actual >= legacy
    } else {
        (min..=max).contains(&rev)
    }
}
pub(crate) fn factory(
    data: &[u8],
    cap: usize,
    p: &crate::plan::Profile,
    revision: Option<u32>,
) -> bool {
    if data.len() > cap
        || !header(data, p.boot_offset, p.chip_id)
        || !revision_matches(data, p.boot_offset, p.chip_id, revision)
    {
        return false;
    }
    for table in (p.boot_offset + 4096..data.len()).step_by(4096) {
        let mut app = false;
        for entry in data[table..data.len().min(table + 0xc00)].chunks_exact(32) {
            if entry[..2] != [0xaa, 0x50] {
                break;
            }
            let start = u32::from_le_bytes(entry[4..8].try_into().unwrap()) as usize;
            let size = u32::from_le_bytes(entry[8..12].try_into().unwrap()) as usize;
            if size == 0
                || start < table + 4096
                || start.checked_add(size).is_none_or(|end| end > cap)
            {
                app = false;
                break;
            }
            if entry[2] == 0 && size >= 24 && header(data, start, p.chip_id) {
                if !revision_matches(data, start, p.chip_id, revision) {
                    return false;
                }
                app = true;
            }
        }
        if app {
            return true;
        }
    }
    false
}
/// Locate the ESP-IDF partition table and bind each opt-in range to one complete
/// application or publisher-owned filesystem partition. Reserved data never qualifies.
pub(crate) fn upgrade_table(image: &[u8], plan: &Plan) -> Result<usize> {
    use md5::Md5;
    let mut found = None;
    for offset in (4096..image.len()).step_by(4096) {
        let Some(table) = image.get(offset..offset + 4096) else {
            break;
        };
        if !table.starts_with(&[0xaa, 0x50]) {
            continue;
        }
        let mut entries = Vec::new();
        let mut valid = false;
        for (i, entry) in table[..0xc00].chunks_exact(32).enumerate() {
            if entry.starts_with(&[0xeb, 0xeb]) {
                valid = Md5::digest(&table[..i * 32])[..] == entry[16..];
                break;
            }
            if !entry.starts_with(&[0xaa, 0x50]) {
                break;
            }
            let start = u32::from_le_bytes(entry[4..8].try_into()?) as usize;
            let len = u32::from_le_bytes(entry[8..12].try_into()?) as usize;
            let end = start.checked_add(len).context("partition overflow")?;
            if start < offset + 4096
                || len == 0
                || entries.iter().any(|&(a, b, _)| start < b && end > a)
            {
                break;
            }
            let eligible = entry[2] == 0 || (entry[2] == 1 && entry[3] >= 0x80);
            entries.push((start, end, eligible));
        }
        if valid
            && plan
                .ranges
                .iter()
                .all(|r| entries.contains(&(r.offset, r.offset + r.length, true)))
        {
            ensure!(found.is_none(), "ambiguous upgrade partition table");
            found = Some(offset);
        }
    }
    found.context("upgrade ranges must match complete application or asset partitions in a checksummed ESP-IDF partition table")
}
pub(crate) fn validate(image: &[u8], p: &Plan) -> Result<()> {
    let board = profile(&p.target)?;
    // 体积 / 哈希 / 厂测布局分码，主机可据此决定回退 esptool 还是直接报错。
    ensure!(
        image.len() == p.size_bytes,
        error::IMAGE_SIZE.failure()
    );
    ensure!(
        hex::encode(Sha256::digest(image)) == p.sha256,
        error::IMAGE_SHA256.failure()
    );
    // 仅 address==0 且 full-image 的厂测合并包才要求 boot/分区表/app 布局。
    // Muse 多段里 @0 的 bootloader 走 selected-ranges，不要求像整包。
    let need_factory = p.address == 0 && p.write_policy == "full-image";
    if need_factory && !factory(image, board.layout_bytes, &board, None) {
        return Err(error::IMAGE_FACTORY.failure().into());
    }
    // 应用区必须是完整 ESP 镜像。截断文件头还在时，写入后 MD5 仍可能一致。
    if !need_factory && !segment_image_ok(image, p.address, board.chip_id, board.boot_offset) {
        return Err(error::IMAGE_FACTORY.failure().into());
    }
    Ok(())
}

/// 分段地址对应的内容检查。ota/phy/nvs 等数据段没有镜像头，保持放行。
/// 0x10000 既可能是 Muse 分区表，也可能是厂测应用。
fn segment_image_ok(data: &[u8], address: usize, chip: u16, boot_offset: usize) -> bool {
    let image = esp_image_complete(data, chip);
    let table = data.len() >= 32 && data[0] == 0xaa && data[1] == 0x50;
    if address == boot_offset {
        return image;
    }
    if address == 0x8000 {
        return table;
    }
    if address == 0x10000 {
        return table || image;
    }
    if matches!(address, 0x20000 | 0x90000 | 0x110000) {
        return image;
    }
    true
}
/// One independently replayable compressed NOR write.
pub struct Chunk {
    /// 输入文件内偏移（切片 data 用）。
    pub(crate) offset: usize,
    /// 芯片绝对写地址 = Plan.address + 文件偏移。
    pub(crate) flash_offset: usize,
    pub(crate) len: usize,
    pub(crate) compressed: Vec<u8>,
}
impl Chunk {
    /// Bytes sent inside FLASH_DEFL_DATA payloads, before SLIP framing.
    pub fn compressed_bytes(&self) -> usize {
        self.compressed.len()
    }
}
fn compress(file_offset: usize, flash_offset: usize, bytes: &[u8]) -> Result<Chunk> {
    let mut encoder = ZlibEncoder::new(Vec::with_capacity(bytes.len() / 2), Compression::best());
    encoder.write_all(bytes)?;
    encoder.write_all(&[255; 3][..bytes.len().next_multiple_of(4) - bytes.len()])?;
    Ok(Chunk {
        offset: file_offset,
        flash_offset,
        len: bytes.len(),
        compressed: encoder.finish()?,
    })
}
/// Compress ordered intervals with bounded workers. A single worker provides the serial baseline.
/// Input must come from [load] or have the same validated identity.
pub fn prepare(image: &[u8], p: &Plan, jobs: usize) -> Result<Vec<Chunk>> {
    ensure!(
        image.len() == p.size_bytes && (1..=16).contains(&jobs),
        "invalid preparation parameters"
    );
    if p.ranges.is_empty() {
        return Ok(Vec::new());
    }
    let base = p.address;
    let parts: Vec<_> = p
        .ranges
        .iter()
        .flat_map(|r| {
            image[r.offset..r.offset + r.length]
                .chunks(p.range_bytes)
                .enumerate()
                .map(move |(i, b)| {
                    let file_offset = r.offset + i * p.range_bytes;
                    (file_offset, base + file_offset, b)
                })
        })
        .collect();
    #[cfg(target_arch = "wasm32")]
    return parts
        .into_iter()
        .map(|(file_offset, flash_offset, b)| compress(file_offset, flash_offset, b))
        .collect();
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::scope(|scope| {
        let handles: Vec<_> = parts
            .chunks(parts.len().div_ceil(jobs))
            .map(|group| {
                scope.spawn(move || {
                    group
                        .iter()
                        .map(|(file_offset, flash_offset, bytes)| {
                            compress(*file_offset, *flash_offset, bytes)
                        })
                        .collect::<Result<Vec<_>>>()
                })
            })
            .collect();
        let mut output = Vec::with_capacity(parts.len());
        for handle in handles {
            output.extend(
                handle
                    .join()
                    .ok()
                    .context("compression worker panicked")??,
            );
        }
        Ok(output)
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    use flate2::read::ZlibDecoder;
    use proptest::prelude::*;
    proptest! {
     #[test]
     fn deflate_preserves_padding(data in proptest::collection::vec(any::<u8>(),1..4097)){
      let chunk=compress(8192,8192,&data).unwrap();let mut actual=Vec::new();ZlibDecoder::new(&chunk.compressed[..]).read_to_end(&mut actual).unwrap();
      prop_assert_eq!(&actual[..data.len()],&data[..]);prop_assert!(actual[data.len()..].iter().all(|v|*v==255));
      prop_assert_eq!(actual.len(),data.len().next_multiple_of(4));
      prop_assert_eq!(chunk.flash_offset,8192);
     }
    }
    #[test]
    fn parallel_output_is_ordered_and_identical() {
        let data: Vec<_> = (0..260001usize)
            .map(|i| (i.wrapping_mul(47) >> 3) as u8)
            .collect();
        let manifest = serde_json::json!({"target":"esp-idf/wio-tracker-l2","version":1,"format":"esp32s3-factory-bin","address":0,"sizeBytes":data.len(),"sha256":"a".repeat(64),"baud":115200,"writePolicy":"selected-ranges","erasePolicy":"touched-sectors","ranges":[{"offset":0,"length":69632},{"offset":77824,"length":data.len()-77824}],"rangeBytes":65536});
        let p = crate::plan::parse(&serde_json::to_vec(&manifest).unwrap()).unwrap();
        let a = prepare(&data, &p, 1).unwrap();
        let b = prepare(&data, &p, 4).unwrap();
        assert_eq!(a.len(), b.len());
        for (x, y) in a.iter().zip(&b) {
            assert_eq!(x.offset, y.offset);
            assert_eq!(x.flash_offset, y.flash_offset);
            assert_eq!(x.compressed, y.compressed);
        }
    }
    #[test]
    fn prepare_applies_non_zero_flash_base() {
        let data = vec![0u8; 8192];
        let manifest = serde_json::json!({"target":"esp-idf/wio-tracker-l2","version":1,"format":"esp32s3-factory-bin","address":0x90000,"sizeBytes":data.len(),"sha256":"a".repeat(64),"baud":115200,"writePolicy":"full-image","erasePolicy":"touched-sectors","rangeBytes":65536});
        let p = crate::plan::parse(&serde_json::to_vec(&manifest).unwrap()).unwrap();
        let chunks = prepare(&data, &p, 1).unwrap();
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].offset, 0);
        assert_eq!(chunks[0].flash_offset, 0x90000);
    }

    /// 构造带 1 段数据和 checksum 的最小 ESP 镜像，供分段校验单测使用。
    fn esp_image(chip: u16) -> Vec<u8> {
        let payload = [0xa5u8; 16];
        let mut data = vec![0u8; 24];
        data[0] = 0xe9;
        data[1] = 1;
        data[12..14].copy_from_slice(&chip.to_le_bytes());
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        data.extend_from_slice(&payload);
        let mut checksum = 0xefu8;
        for byte in payload {
            checksum ^= byte;
        }
        while data.len() % 16 != 15 {
            data.push(0);
        }
        data.push(checksum);
        data
    }

    #[test]
    fn validate_skips_factory_layout_for_selected_ranges_at_zero() {
        // Muse @0 boot 段：非整包，不要求分区表，但仍须是合法 boot 镜像。
        let data = esp_image(9);
        let sha = hex::encode(Sha256::digest(&data));
        let manifest = serde_json::json!({
            "version":1,"target":"esp-idf/reterminal-e1001","format":"esp32s3-factory-bin",
            "address":0,"sizeBytes":data.len(),"sha256":sha,"baud":115200,
            "writePolicy":"selected-ranges","erasePolicy":"touched-sectors",
            "ranges":[{"offset":0,"length": data.len()}]
        });
        let p = crate::plan::parse(&serde_json::to_vec(&manifest).unwrap()).unwrap();
        validate(&data, &p).expect("boot segment must not require factory layout");

        // 同内容若声明 full-image，仍应因缺厂测布局失败。
        let full = serde_json::json!({
            "version":1,"target":"esp-idf/reterminal-e1001","format":"esp32s3-factory-bin",
            "address":0,"sizeBytes":data.len(),"sha256":sha,"baud":115200,
            "writePolicy":"full-image","erasePolicy":"touched-sectors"
        });
        let full_plan = crate::plan::parse(&serde_json::to_vec(&full).unwrap()).unwrap();
        let err = validate(&data, &full_plan).unwrap_err();
        let f = error::FlashError::classify(&err);
        assert_eq!(f.code, "image.factory_layout_mismatch");
    }

    #[test]
    fn validate_splits_size_and_sha_codes() {
        let data = vec![0u8; 4096];
        let sha = hex::encode(Sha256::digest(&data));
        let base = serde_json::json!({
            "version":1,"target":"esp-idf/reterminal-e1001","format":"esp32s3-factory-bin",
            "address":0x90000,"sizeBytes":4096,"sha256":sha,"baud":115200,
            "writePolicy":"full-image","erasePolicy":"touched-sectors"
        });
        let mut bad_size = base.clone();
        bad_size["sizeBytes"] = serde_json::json!(8192);
        // sizeBytes 与文件不符时，plan 仍可解析（plan 不管文件），validate 报 size。
        let p_size = crate::plan::parse(&serde_json::to_vec(&bad_size).unwrap()).unwrap();
        let e_size = error::FlashError::classify(&validate(&data, &p_size).unwrap_err());
        assert_eq!(e_size.code, "image.size_mismatch");

        let mut bad_sha = base;
        bad_sha["sha256"] = serde_json::json!("ab".repeat(32));
        let p_sha = crate::plan::parse(&serde_json::to_vec(&bad_sha).unwrap()).unwrap();
        let e_sha = error::FlashError::classify(&validate(&data, &p_sha).unwrap_err());
        assert_eq!(e_sha.code, "image.sha256_mismatch");
    }

    fn plan_at(address: usize, data: &[u8], policy: &str) -> crate::plan::Plan {
        let sha = hex::encode(Sha256::digest(data));
        let mut manifest = serde_json::json!({
            "version":1,"target":"esp-idf/reterminal-e1001","format":"esp32s3-factory-bin",
            "address":address,"sizeBytes":data.len(),"sha256":sha,"baud":115200,
            "writePolicy":policy,"erasePolicy":"touched-sectors"
        });
        if policy == "selected-ranges" {
            manifest["ranges"] = serde_json::json!([{"offset":0,"length":data.len()}]);
        }
        crate::plan::parse(&serde_json::to_vec(&manifest).unwrap()).unwrap()
    }

    #[test]
    fn reject_non_image_app_at_e1001_slot() {
        // 没有 0xE9 头的短文件不能写进 0x90000。size/sha 通过也不能放行。
        let junk = vec![0x5au8; 809];
        let err = validate(&junk, &plan_at(0x90000, &junk, "selected-ranges")).unwrap_err();
        assert_eq!(
            error::FlashError::classify(&err).code,
            "image.factory_layout_mismatch"
        );

        let app = esp_image(9);
        validate(&app, &plan_at(0x90000, &app, "selected-ranges")).unwrap();

        // 截断后仍保留镜像头，必须拒绝，否则 MD5 对上会误报安装成功。
        let truncated = app[..24].to_vec();
        let err = validate(&truncated, &plan_at(0x90000, &truncated, "selected-ranges")).unwrap_err();
        assert_eq!(
            error::FlashError::classify(&err).code,
            "image.factory_layout_mismatch"
        );

        let mut table = vec![0u8; 4096];
        table[0] = 0xaa;
        table[1] = 0x50;
        validate(&table, &plan_at(0x8000, &table, "selected-ranges")).unwrap();
        validate(&table, &plan_at(0x10000, &table, "selected-ranges")).unwrap();
        validate(&app, &plan_at(0x10000, &app, "selected-ranges")).unwrap();

        // ota 数据段没有镜像头，不能按应用镜像拒绝。
        let ota = vec![0x01u8; 4096];
        validate(&ota, &plan_at(0x17000, &ota, "selected-ranges")).unwrap();
    }
}
