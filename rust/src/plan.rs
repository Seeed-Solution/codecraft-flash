//! Deployment planning.
//! - `ranges[].offset` / `ranges[].length`：相对输入 BIN/app 文件的字节偏移。
//! - `Plan.address`：写入芯片的起始绝对地址；芯片写地址 = address + file_offset。
//! - address=0 且厂测形态：保持合并厂测 BIN 校验；address≠0：应用区/分区小包，跳过厂测布局。
use crate::error::{FlashError, CAPACITY, MANIFEST};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Profile {
    pub id: String,
    pub format: String,
    pub chip: String,
    pub chip_id: u16,
    pub boot_offset: usize,
    pub layout_bytes: usize,
    pub physical_bytes: Option<usize>,
    pub bauds: Vec<u32>,
    pub variants: Vec<String>,
    pub transport: String,
    pub usb: Option<Usb>,
    pub skus: Vec<String>,
    pub default_baud: u32,
}
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Usb {
    pub usb_vendor_id: u16,
    pub usb_product_id: u16,
}
pub(crate) fn profiles() -> Result<Vec<Profile>> {
    Ok(serde_json::from_str(include_str!("../../go/targets.json"))?)
}
pub(crate) fn profile(id: &str) -> Result<Profile> {
    profiles()?
        .into_iter()
        .find(|p| p.id == id)
        .context("unknown board target")
}
#[derive(Clone, Deserialize, Serialize, Debug)]
#[serde(deny_unknown_fields)]
struct Region {
    offset: usize,
    length: usize,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Manifest {
    version: u32,
    target: String,
    format: String,
    address: usize,
    size_bytes: usize,
    sha256: String,
    baud: u32,
    write_policy: String,
    erase_policy: String,
    variant: Option<String>,
    ranges: Option<Vec<Region>>,
    upgrade_ranges: Option<Vec<Region>>,
    range_bytes: Option<usize>,
    block_bytes: Option<usize>,
    max_retries: Option<usize>,
    #[serde(rename = "post_flash_config")]
    config: Option<Provision>,
    #[serde(rename = "precheck_fields")]
    fields: Option<Vec<Field>>,
}
#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub(crate) struct Provision {
    pub(crate) protocol: String,
    pub(crate) app_id: String,
    pub(crate) schema_version: u16,
    pub(crate) baud_rate: u32,
}
#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub(crate) struct Field {
    pub(crate) key: String,
    pub(crate) name: String,
    #[serde(rename = "type")]
    pub(crate) kind: String,
    #[serde(default)]
    pub(crate) secret: bool,
    #[serde(rename = "required")]
    pub(crate) required: Option<bool>,
    pub(crate) default: Option<Value>,
    /// Hub v1.2：表单字段可选提示文案（仅展示，不影响烧录；保留字段以通过 deny_unknown_fields）。
    #[serde(default)]
    #[allow(dead_code)]
    pub(crate) tooltip: Option<String>,
    /// 硬件 app-config 约束：透传给 Hub 表单（CLI issue #14）。
    #[serde(default)]
    #[allow(dead_code)]
    pub(crate) max_bytes: Option<i64>,
    #[serde(default)]
    #[allow(dead_code)]
    pub(crate) minimum: Option<i64>,
    #[serde(default)]
    #[allow(dead_code)]
    pub(crate) maximum: Option<i64>,
}
/// Planned sector interval. The final erase may extend past the final image byte.
#[derive(Clone, Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Range {
    pub offset: usize,
    pub length: usize,
    pub erase_end: usize,
}
/// Validated deployment settings. Build from deployment JSON with [parse].
#[derive(Clone, Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    #[serde(skip)]
    pub(crate) config: Option<Provision>,
    #[serde(skip)]
    pub(crate) fields: Vec<Field>,
    pub(crate) target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    variant: Option<String>,
    /// 芯片绝对起始地址（4KiB 对齐）。文件内 ranges 仍从 0 起算。
    pub(crate) address: usize,
    pub(crate) size_bytes: usize,
    pub(crate) sha256: String,
    pub(crate) baud: u32,
    pub(crate) write_policy: String,
    write_bytes: usize,
    pub(crate) range_bytes: usize,
    pub(crate) block_bytes: usize,
    #[serde(skip)]
    pub(crate) native_read_block: Option<usize>,
    pub(crate) max_retries: usize,
    pub(crate) ranges: Vec<Range>,
}
impl Plan {
    /// Total bytes covered by the selected intervals.
    pub fn write_bytes(&self) -> usize {
        self.write_bytes
    }
    /// Select a native write packet size after the shared manifest has been validated.
    /// The ESP32-S3 stub permits 16 KiB DATA blocks. The USB-OTG transport
    /// applies its own 2 KiB ceiling during chip qualification.
    pub fn with_native_write_block(mut self, bytes: usize) -> Result<Self, FlashError> {
        if !matches!(bytes, 1024 | 2048 | 4096 | 8192 | 16384) {
            return Err(MANIFEST.failure_in("prepare"));
        }
        self.block_bytes = bytes;
        Ok(self)
    }

    /// Select the initial device-to-host packet size for a verified byte readback.
    /// The pinned stub caps each READ_FLASH packet at 4096 bytes.
    pub fn with_native_read_block(mut self, bytes: usize) -> Result<Self, FlashError> {
        if !matches!(bytes, 128 | 256 | 512 | 1024 | 2048 | 4096) {
            return Err(MANIFEST.failure_in("prepare"));
        }
        self.native_read_block = Some(bytes);
        Ok(self)
    }

    /// Board target ID bound to this deployment.
    pub fn target(&self) -> &str {
        &self.target
    }
}
pub fn chip_name(target: &str) -> Result<String, FlashError> {
    profile(target)
        .map(|p| p.chip)
        .map_err(|_| MANIFEST.failure_in("prepare"))
}
fn check_fields(m: &Manifest) -> Result<()> {
    if m.config.is_none() && m.fields.is_none() {
        return Ok(());
    }
    let c = m
        .config
        .as_ref()
        .context("missing provisioning declaration")?;
    ensure!(
        // 硬件当前固件回报 serial-json-v2；Muse 存量仍是 v1，两种都要放行。
        (c.protocol == "serial-json-v1" || c.protocol == "serial-json-v2")
            && (1..=96).contains(&c.app_id.len())
            && c.app_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
            && c.schema_version > 0
            && (9600..=921600).contains(&c.baud_rate),
        "invalid provisioning declaration"
    );
    let fields = m.fields.as_ref().context("missing fields")?;
    ensure!((1..=64).contains(&fields.len()), "invalid field count");
    let mut seen = HashSet::from(["prototype", "constructor"]);
    for f in fields {
        ensure!(
            f.key.len() <= 64
                && f.key
                    .as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_alphabetic)
                && f.key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
                && seen.insert(&f.key)
                && !f.name.trim().is_empty()
                && matches!(f.kind.as_str(), "integer" | "string"),
            "invalid configuration field"
        );
        if let Some(v) = &f.default {
            ensure!(
                !f.secret
                    && ((f.kind == "string" && v.is_string())
                        || (f.kind == "integer"
                            && v.as_i64()
                                .is_some_and(|n| n.unsigned_abs() <= 9007199254740991))),
                "invalid field default"
            );
        }
    }
    Ok(())
}
fn normalize(v: &mut Value) -> Result<()> {
    match v {
        Value::Null => bail!("null manifest field"),
        Value::Object(m) => {
            for x in m.values_mut() {
                normalize(x)?
            }
        }
        Value::Array(a) => {
            for x in a {
                normalize(x)?
            }
        }
        Value::Number(n) if n.is_f64() => {
            let x = n.as_f64().context("invalid number")?;
            if x.fract() == 0. && x.abs() <= 9007199254740991. {
                *v = json!(x as i64);
            }
        }
        _ => {}
    }
    Ok(())
}
fn deployment(doc: Value) -> Result<Value> {
    if doc.get("version").is_some() && doc.get("target").is_some() {
        return Ok(doc);
    }
    if doc["kind"] == "firmware-release" {
        let p = profile(doc["target"].as_str().context("target")?)?;
        let l = &doc["layout"];
        let img = &doc["image"];
        ensure!(
            matches!(doc["schema_version"].as_u64(), Some(1 | 2))
                && doc["format"] == "bin"
                && doc["purpose"] == "factory"
                && l["chip"] == p.format.trim_end_matches("-factory-bin")
                && l["format"] == "bin"
                && l["purpose"] == "factory"
                && l["address_space"] == "flash"
                && l["base_address"] == 0
                && l["flash_capacity"]
                    .as_u64()
                    .is_some_and(|c| if p.id.starts_with("esp/") {
                        c >= img["size"].as_u64().unwrap_or(u64::MAX) && c <= p.layout_bytes as u64
                    } else {
                        c == p.layout_bytes as u64
                    })
                && l["write_range"]["start"] == 0
                && l["write_range"]["end"] == img["size"],
            "invalid release layout"
        );
        let mut m = json!({"version":1,"target":p.id,"format":p.format,"address":0,"sizeBytes":img["size"],"sha256":img["sha256"],"baud":p.default_baud,"writePolicy":"full-image","erasePolicy":"touched-sectors"});
        if !doc["variant"].is_null() {
            m["variant"] = doc["variant"].clone();
        }
        return Ok(m);
    }
    let block = if doc["type"] == "flash-firmware" {
        &doc
    } else {
        let mut matches = doc["deployment"]["blocks"]
            .as_array()
            .context("expected deployment blocks")?
            .iter()
            .filter(|v| v["type"] == "flash-firmware");
        let one = matches.next().context("missing firmware block")?;
        ensure!(matches.next().is_none(), "multiple firmware blocks");
        one
    };
    let c = &block["config"];
    // 单段非 0 / 厂测 @0 均走 bin；多段 Muse/full_flash 由上层 flashSegments 编排，不经此投影。
    ensure!(
        c["flash_mode"] == "bin"
            && ["full_flash", "muse_gadget"]
                .iter()
                .all(|k| c.get(k).is_none_or(|v| v == false))
            && c.get("erase_policy").is_none_or(|v| v == "touched_sectors"),
        "unsupported deployment"
    );
    let flash_address = parse_flash_address(
        c.get("flash_address")
            .and_then(|v| v.as_str())
            .unwrap_or("0x0"),
    )
    .context("invalid flash_address")?;
    let id = c
        .get("mcu_target")
        .map(|v| {
            v.as_str()
                .filter(|s| !s.is_empty())
                .context("invalid target")
        })
        .transpose()?;
    let sku = c
        .get("device_id")
        .map(|v| v.as_str().filter(|s| !s.is_empty()).context("invalid SKU"))
        .transpose()?;
    let catalog = profiles()?;
    let by_sku = catalog
        .iter()
        .find(|p| p.skus.iter().any(|s| Some(s.as_str()) == sku));
    let target = id
        .or_else(|| by_sku.map(|p| p.id.as_str()))
        .context("missing target")?;
    let p = profile(target)?;
    ensure!(
        by_sku.is_none_or(|other| other.id == p.id)
            && sku.is_none_or(|s| p.skus.is_empty() || p.skus.iter().any(|x| x == s)),
        "SKU mismatch"
    );
    let size = c["firmware_size"].as_str().context("missing size")?;
    let n = size.parse::<usize>()?;
    ensure!(n.to_string() == size, "invalid size");
    let policy = match c["write_policy"].as_str() {
        Some("full_image") => "full-image",
        Some("quick_upgrade") => "quick-upgrade",
        Some("selected_ranges") => "selected-ranges",
        _ => bail!("invalid write policy"),
    };
    let mut m = json!({"version":1,"target":target,"format":p.format,"address":flash_address,"sizeBytes":n,"sha256":c["firmware_sha256"],"baud":c["flash_baud_rate"],"writePolicy":policy,"erasePolicy":"touched-sectors"});
    for (a, b) in [
        ("mcu_variant", "variant"),
        ("flash_ranges", "ranges"),
        ("flash_upgrade_ranges", "upgradeRanges"),
        ("flash_range_bytes", "rangeBytes"),
        ("flash_block_bytes", "blockBytes"),
        ("flash_max_retries", "maxRetries"),
        ("post_flash_config", "post_flash_config"),
        ("precheck_fields", "precheck_fields"),
    ] {
        if let Some(v) = c.get(a) {
            m[b] = v.clone();
        }
    }
    Ok(m)
}

/// 解析 Hub `flash_address`（如 `0x0` / `0x90000`）为芯片绝对字节地址。
fn parse_flash_address(raw: &str) -> Result<usize> {
    let s = raw.trim();
    let n = if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        usize::from_str_radix(hex, 16)?
    } else {
        s.parse::<usize>()?
    };
    Ok(n)
}
/// Parse a canonical manifest, Hub block or factory release. Reject overlaps and layout violations.
/// ```
/// assert!(mcu_esptool::plan::parse(b"{}").is_err());
/// ```
pub fn parse(bytes: &[u8]) -> Result<Plan, FlashError> {
    parse_document(bytes).map_err(|e| {
        // 镜像超出板型布局属于「设备放不下」，单独返回容量不足码；
        // 其余校验失败统一为 manifest.invalid，且不向外泄露内部诊断细节。
        if e.is::<ExceedsLayout>() {
            CAPACITY.failure_in("prepare")
        } else {
            MANIFEST.failure_in("prepare")
        }
    })
}

/// 镜像大小超出板型布局的内部标记错误。
///
/// 只在 manifest 其它字段都合法时才产生：这样「安装包本身损坏」仍报 manifest.invalid，
/// 只有「包是好的但设备放不下」才报 flash.capacity_mismatch，Hub 才能展示正确文案。
#[derive(Debug)]
struct ExceedsLayout;
impl std::fmt::Display for ExceedsLayout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("image exceeds the board flash layout")
    }
}
impl std::error::Error for ExceedsLayout {}

/// 有 variants 时缺省：优先 gx（Indicator 产品默认），否则取列表第一项。
fn default_board_variant(p: &Profile) -> Option<String> {
    if p.variants.is_empty() {
        return None;
    }
    if p.variants.iter().any(|v| v == "gx") {
        return Some("gx".into());
    }
    Some(p.variants[0].clone())
}

/// 解析 board variant；缺省补默认，避免 Indicator Muse 等路径因缺字段必然失败。
fn resolve_board_variant(p: &Profile, requested: Option<&str>) -> Result<Option<String>> {
    if p.variants.is_empty() {
        ensure!(requested.is_none(), "invalid board variant");
        return Ok(None);
    }
    match requested {
        Some(v) if !v.is_empty() => {
            ensure!(p.variants.iter().any(|x| x == v), "invalid board variant");
            Ok(Some(v.to_string()))
        }
        _ => Ok(default_board_variant(p)),
    }
}

fn parse_document(bytes: &[u8]) -> Result<Plan> {
    let mut doc = deployment(serde_json::from_slice(bytes)?)?;
    normalize(&mut doc)?;
    let mut m: Manifest = serde_json::from_value(doc)?;
    let p = profile(&m.target)?;
    // 有 variants 的板缺省补 gx（或首项），与 Web/Go 对齐。
    m.variant = resolve_board_variant(&p, m.variant.as_deref())?;
    // address=0：厂测合并包，size 仍须落在板型布局内；address≠0：应用/分区小包，须 4KiB 对齐且不越界。
    let size_ok = if m.address == 0 {
        (24..=p.layout_bytes).contains(&m.size_bytes)
    } else {
        m.address % 4096 == 0
            && m.size_bytes > 0
            && m.address
                .checked_add(m.size_bytes)
                .is_some_and(|end| end <= p.layout_bytes)
    };
    // 大小是否超出布局：address=0 看整包；address≠0 须先 4KiB 对齐，再看 address+size 是否越界。
    // 地址未对齐、size 为 0 等仍属于非法 manifest，不算容量问题。
    let exceeds_layout = if m.address == 0 {
        m.size_bytes > p.layout_bytes
    } else {
        m.address.is_multiple_of(4096)
            && m.size_bytes > 0
            && m.address
                .checked_add(m.size_bytes)
                .is_some_and(|end| end > p.layout_bytes)
    };
    ensure!(
        m.version == 1
            && m.format == p.format
            && m.erase_policy == "touched-sectors"
            && (size_ok || exceeds_layout)
            && p.bauds.contains(&m.baud)
            && m.sha256.len() == 64
            && m.sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "invalid image manifest"
    );
    // quick-upgrade 依赖厂测分区表比对，仅允许 address=0。
    ensure!(
        m.address == 0 || m.write_policy != "quick-upgrade",
        "quick-upgrade requires address 0"
    );
    ensure!(
        match &m.variant {
            None => p.variants.is_empty(),
            Some(v) => p.variants.contains(v),
        },
        "invalid board variant"
    );
    check_fields(&m)?;
    let (range_bytes, block_bytes, max_retries) = (
        m.range_bytes.unwrap_or(262144),
        m.block_bytes.unwrap_or(4096),
        m.max_retries.unwrap_or(2),
    );
    ensure!(
        matches!(range_bytes, 65536 | 131072 | 262144 | 524288)
            && matches!(block_bytes, 1024 | 2048 | 4096)
            && max_retries <= 3,
        "unsupported transfer settings"
    );
    if let Some(rs) = &m.upgrade_ranges {
        ensure!((1..=256).contains(&rs.len()), "invalid upgrade range count");
        let mut end = 0;
        for r in rs {
            ensure!(
                r.offset >= end && r.offset % 4096 == 0 && r.length > 0 && r.length % 4096 == 0,
                "invalid upgrade sector range"
            );
            end = r
                .offset
                .checked_add(r.length)
                .context("upgrade range overflow")?;
            ensure!(end <= m.size_bytes, "upgrade range outside BIN");
        }
    }
    let regions = match (m.write_policy.as_str(), m.ranges) {
        ("quick-upgrade", None) => m
            .upgrade_ranges
            .context("publisher upgrade ranges required")?,
        ("full-image", None) => vec![Region {
            offset: 0,
            length: m.size_bytes,
        }],
        ("selected-ranges", Some(rs)) if (1..=256).contains(&rs.len()) => rs,
        _ => bail!("invalid write ranges"),
    };
    let mut prev = 0;
    let mut ranges = Vec::new();
    let mut write_bytes = 0;
    for r in regions {
        let end = r.offset.checked_add(r.length).context("range overflow")?;
        ensure!(
            r.length > 0
                && r.offset >= prev
                && r.offset % 4096 == 0
                && end <= m.size_bytes
                && (end == m.size_bytes || end % 4096 == 0),
            "invalid range"
        );
        ranges.push(Range {
            offset: r.offset,
            length: r.length,
            erase_end: end.next_multiple_of(4096),
        });
        prev = end;
        write_bytes += r.length;
    }
    // 其它字段全部合法，唯独镜像超出板型布局：此时才返回容量不足（见 ExceedsLayout）。
    if exceeds_layout {
        return Err(ExceedsLayout.into());
    }
    Ok(Plan {
        config: m.config,
        fields: m.fields.unwrap_or_default(),
        target: m.target,
        variant: m.variant,
        address: m.address,
        size_bytes: m.size_bytes,
        baud: m.baud,
        sha256: m.sha256,
        write_policy: m.write_policy,
        range_bytes,
        block_bytes,
        native_read_block: None,
        max_retries,
        ranges,
        write_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_keeps_non_zero_flash_address() {
        let doc = serde_json::json!({
            "version":1,"target":"esp-idf/reterminal-e1002","format":"esp32s3-factory-bin",
            "address":0x90000,"sizeBytes":4096,"sha256":"a".repeat(64),"baud":115200,
            "writePolicy":"full-image","erasePolicy":"touched-sectors"
        });
        let plan = parse(&serde_json::to_vec(&doc).unwrap()).unwrap();
        assert_eq!(plan.address, 0x90000);
        assert_eq!(plan.write_bytes(), 4096);
    }

    #[test]
    fn parse_rejects_unaligned_non_zero_address() {
        let doc = serde_json::json!({
            "version":1,"target":"esp-idf/reterminal-e1002","format":"esp32s3-factory-bin",
            "address":100,"sizeBytes":4096,"sha256":"a".repeat(64),"baud":115200,
            "writePolicy":"full-image","erasePolicy":"touched-sectors"
        });
        assert!(parse(&serde_json::to_vec(&doc).unwrap()).is_err());
    }

    #[test]
    fn hub_block_projects_hex_flash_address() {
        let doc = serde_json::json!({
            "type":"flash-firmware",
            "config":{
                "mcu_target":"esp-idf/reterminal-e1002","flash_mode":"bin","flash_address":"0x90000",
                "write_policy":"full_image","firmware_size":"4096","flash_baud_rate":115200,
                "firmware_sha256":"a".repeat(64)
            }
        });
        let plan = parse(&serde_json::to_vec(&doc).unwrap()).unwrap();
        assert_eq!(plan.address, 0x90000);
    }
}
