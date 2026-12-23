use super::Board;
use crate::error;
use anyhow::{ensure, Result};

pub(super) struct Block {
    pub address: usize,
    pub bytes: Vec<u8>,
    pub present: Vec<bool>,
    pub count: usize,
}
pub(super) struct Image {
    pub blocks: Vec<Block>,
    pub size: usize,
}
impl Image {
    pub fn parse(board: Board, file: &[u8]) -> Result<Self> {
        let (base, cells) = match board {
            Board::Wio => {
                ensure!(file.len() >= 8, error::ARD_IMAGE.failure());
                let sp = u32::from_le_bytes(file[..4].try_into()?);
                let pc = u32::from_le_bytes(file[4..8].try_into()?);
                ensure!(
                    sp > 0x20000000
                        && sp <= 0x20030000
                        && sp % 8 == 0
                        && pc & 1 == 1
                        && (0x4000..0x4000 + file.len()).contains(&((pc & !1) as usize)),
                    error::ARD_IMAGE.failure()
                );
                // 向量表合法说明是正经的 Wio 应用，只是超出 0x4000 之后的 496 KiB 应用区：
                // 属于「设备放不下」，返回容量码，Hub 才会提示存储空间不足而不是「无法安装」。
                ensure!(file.len() <= WIO_APP_BYTES, error::CAPACITY.failure());
                (0x4000, file.iter().copied().map(Some).collect())
            }
            Board::Grove => (0, intel_hex(file)?),
        };
        let mut blocks = Vec::new();
        let mut size = 0;
        let step = board.block_size();
        for (index, chunk) in cells.chunks(step).enumerate() {
            let count = chunk.iter().flatten().count();
            if count == 0 {
                continue;
            }
            let mut bytes = vec![0xff; step];
            let mut present = vec![false; step];
            for (i, value) in chunk.iter().enumerate() {
                if let Some(b) = value {
                    bytes[i] = *b;
                    present[i] = true;
                }
            }
            blocks.push(Block {
                address: base + index * step,
                bytes,
                present,
                count,
            });
            size += count;
        }
        Ok(Self { blocks, size })
    }
}

/// Wio Terminal（ATSAMD51P19A，512 KiB）去掉 16 KiB UF2 引导区后的应用区大小。
const WIO_APP_BYTES: usize = 0x7c000;
/// Grove Beginner Kit（ATmega328P + Optiboot）应用区上限：0x7E00 起是 Optiboot 引导区。
const GROVE_APP_BYTES: usize = 0x7e00;
/// ATmega328P 物理 Flash 总量 32 KiB。
const GROVE_FLASH_BYTES: usize = 0x8000;

// Intel HEX addresses are byte addresses. Optiboot takes word addresses on the wire.
fn intel_hex(file: &[u8]) -> Result<Vec<Option<u8>>> {
    ensure!(file.len() <= 1024 * 1024, error::ARD_IMAGE.failure());
    let text = std::str::from_utf8(file).map_err(|_| error::ARD_IMAGE.failure())?;
    let mut cells = vec![None; GROVE_APP_BYTES];
    let mut base = 0usize;
    let mut eof = false;
    // 越出应用区的数据先记下、不立即失败：整份 HEX 其余部分仍按原规则校验，
    // HEX 本身损坏仍是 arduino.image_invalid；合法时再按越界位置决定错误码（见函数末尾）。
    let mut exceeds_flash = false;
    let mut in_bootloader = false;
    for line in text.lines() {
        let raw = line
            .strip_prefix(':')
            .ok_or_else(|| error::ARD_IMAGE.failure())?;
        ensure!(
            !eof && (10..=520).contains(&raw.len()),
            error::ARD_IMAGE.failure()
        );
        let r = hex::decode(raw).map_err(|_| error::ARD_IMAGE.failure())?;
        let n = r[0] as usize;
        ensure!(
            n + 5 == r.len() && r.iter().fold(0u8, |acc, x| acc.wrapping_add(*x)) == 0,
            error::ARD_IMAGE.failure()
        );
        let addr = u16::from_be_bytes([r[1], r[2]]) as usize;
        let data = &r[4..4 + n];
        match r[3] {
            0 => {
                let start = base
                    .checked_add(addr)
                    .ok_or_else(|| error::ARD_IMAGE.failure())?;
                let end = start
                    .checked_add(n)
                    .ok_or_else(|| error::ARD_IMAGE.failure())?;
                // n=0 的数据记录不占空间，保持原行为（越界即 arduino.image_invalid）。
                if n > 0 && end > GROVE_FLASH_BYTES {
                    exceeds_flash = true;
                    continue;
                }
                if n > 0 && end > GROVE_APP_BYTES {
                    in_bootloader = true;
                    continue;
                }
                let range = cells
                    .get_mut(start..end)
                    .ok_or_else(|| error::ARD_IMAGE.failure())?;
                for (slot, value) in range.iter_mut().zip(data) {
                    ensure!(slot.replace(*value).is_none(), error::ARD_IMAGE.failure());
                }
            }
            1 if n == 0 && addr == 0 => eof = true,
            2 | 4 if n == 2 && addr == 0 => {
                base = (u16::from_be_bytes([data[0], data[1]]) as usize)
                    << if r[3] == 2 { 4 } else { 16 }
            }
            _ => return Err(error::ARD_IMAGE.failure().into()),
        }
    }
    ensure!(
        eof && cells[0].is_some() && cells[1].is_some(),
        error::ARD_IMAGE.failure()
    );
    // 超出 32 KiB 物理 Flash：无论如何都放不下 → 容量不足（Hub 提示「设备存储空间不足」）。
    ensure!(!exceeds_flash, error::CAPACITY.failure());
    // 只落在 [0x7E00, 0x8000)：是未裁剪 Optiboot 的 with_bootloader.hex，仍属包格式问题，行为不变。
    ensure!(!in_bootloader, error::ARD_IMAGE.failure());
    Ok(cells)
}
