use super::*;
use std::{collections::VecDeque, io};

struct Transcript {
    steps: VecDeque<(Vec<u8>, Vec<u8>)>,
    pending: VecDeque<u8>,
}
impl Transcript {
    fn step(&mut self, command: impl AsRef<[u8]>, reply: impl AsRef<[u8]>) {
        self.steps
            .push_back((command.as_ref().to_vec(), reply.as_ref().to_vec()));
    }
}
impl Write for Transcript {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let (command, answer) = self.steps.pop_front().expect("unexpected write");
        assert_eq!(buf, command);
        assert!(self.pending.is_empty());
        self.pending.extend(answer);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl Read for Transcript {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = buf.len().min(self.pending.len()).min(23);
        assert!(n > 0, "unexpected read");
        for b in &mut buf[..n] {
            *b = self.pending.pop_front().unwrap();
        }
        Ok(n)
    }
}
#[test]
fn native_optiboot_preserves_flash_outside_the_hex_and_verifies_the_page() {
    let mut image = Image::parse(Board::Grove, b":020000000C945E\n:00000001FF").unwrap();
    let mut p = Transcript {
        steps: VecDeque::new(),
        pending: VecDeque::new(),
    };
    p.step([0x30, 0x20], [0x14, 0x10]);
    p.step([0x75, 0x20], [0x14, 0x1e, 0x95, 0x0f, 0x10]);
    let initial = vec![0x4d; 128];
    let mut expected = initial.clone();
    expected[..2].copy_from_slice(&[0x0c, 0x94]);
    let read = |data: &[u8]| [&[0x14][..], data, &[0x10]].concat();
    let addr = [0x55, 0, 0, 0x20];
    let ok = [0x14, 0x10];
    p.step(addr, ok);
    p.step([0x74, 0, 128, b'F', 0x20], read(&initial));
    p.step(addr, ok);
    p.step([&[0x64, 0, 128, b'F'][..], &expected, &[0x20]].concat(), ok);
    p.step(addr, ok);
    p.step([0x74, 0, 128, b'F', 0x20], read(&expected));
    p.step([0x51, 0x20], ok);
    let mut loader = Loader {
        board: Board::Grove,
        port: &mut p,
    };
    loader.identify().unwrap();
    let mut receipt = json!({});
    program(&mut loader, &mut image, &mut receipt).unwrap();
    assert_eq!(receipt["verifiedBytes"], 128);
    assert_eq!(receipt["status"], "verified");
    assert!(p.steps.is_empty());
}
#[test]
fn native_wio_one_block_matches_stock_monitor_commands_and_full_readback() {
    let mut bin = vec![0x31; 8192];
    bin[..4].copy_from_slice(&0x20030000u32.to_le_bytes());
    bin[4..8].copy_from_slice(&0x4101u32.to_le_bytes());
    let mut image = Image::parse(Board::Wio, &bin).unwrap();
    let mut p = Transcript {
        steps: VecDeque::new(),
        pending: VecDeque::new(),
    };
    p.step(b"V#", b"v1.1 [Arduino:XYZ] test\n\r\0");
    p.step(b"w41002018,4#", [1, 0x10, 6, 0x60]);
    p.step(b"S20004000,00002000#", []);
    p.step(&bin, []);
    p.step(b"Y20004000,00000000#", b"Y\n\r");
    let ready = |p: &mut Transcript| {
        p.step(b"h41004012,2#", [1, 0]);
        p.step(b"h41004010,2#", [0, 0]);
    };
    ready(&mut p);
    p.step(b"W41004014,00004000#", []);
    p.step(b"W41004004,0000A501#", []);
    ready(&mut p);
    p.step(b"Y00004000,00002000#", b"Y\n\r");
    ready(&mut p);
    let mut address = 0x4000;
    for batch in bin.chunks(2016) {
        let mut commands = String::new();
        for reply in batch.chunks(63) {
            commands.push_str(&format!("R{address:08X},{:08X}#", reply.len()));
            address += reply.len();
        }
        p.step(commands, batch);
    }
    p.step(b"WE000ED0C,05FA0004#", []);
    let mut loader = Loader {
        board: Board::Wio,
        port: &mut p,
    };
    loader.identify().unwrap();
    let mut receipt = json!({});
    program(&mut loader, &mut image, &mut receipt).unwrap();
    assert!(p.steps.is_empty());
    assert_eq!(receipt["programmedBytes"], 8192);
}

/// 生成 Intel HEX：每段 (起始地址, 数据)，每行 16 字节；跨 64 KiB 时插入 04 扩展线性地址记录。
fn ihex(segments: &[(usize, &[u8])]) -> Vec<u8> {
    let record = |kind: u8, addr: u16, data: &[u8]| {
        let mut r = vec![data.len() as u8, (addr >> 8) as u8, addr as u8, kind];
        r.extend_from_slice(data);
        let sum = r.iter().fold(0u8, |a, b| a.wrapping_add(*b));
        r.push(sum.wrapping_neg());
        format!(":{}\n", hex::encode_upper(r))
    };
    let mut out = String::new();
    let mut upper = 0usize;
    for (start, data) in segments {
        for (i, chunk) in data.chunks(16).enumerate() {
            let at = start + i * 16;
            if at >> 16 != upper {
                upper = at >> 16;
                out.push_str(&record(4, 0, &(upper as u16).to_be_bytes()));
            }
            out.push_str(&record(0, at as u16, chunk));
        }
    }
    out.push_str(&record(1, 0, &[]));
    out.into_bytes()
}
fn code(result: anyhow::Result<Image>) -> Option<&'static str> {
    result
        .err()
        .map(|e| e.downcast_ref::<crate::error::FlashError>().unwrap().code)
}
// 超出物理 Flash 的合法镜像 → flash.capacity_mismatch；包本身有问题 → 仍是 arduino.image_invalid。
#[test]
fn grove_oversize_hex_is_capacity_mismatch_but_bad_hex_stays_image_invalid() {
    let app = vec![0x0c; 0x7e00];
    let boot = vec![0x11; 0x200];
    let big = vec![0x0c; 64 * 1024];
    let grove = |file: &[u8]| code(Image::parse(Board::Grove, file));
    // 应用区恰好写满 31.5 KiB：仍可烧录
    assert_eq!(grove(&ihex(&[(0, &app)])), None);
    // E16 测试固件同款：0~64 KiB 连续数据（会先经过 0x7E00 引导区再越过 32 KiB）
    assert_eq!(grove(&ihex(&[(0, &big)])), Some("flash.capacity_mismatch"));
    // 只在 32 KiB 之外多出一行
    assert_eq!(
        grove(&ihex(&[(0, &app), (0x8000, &[1, 2, 3])])),
        Some("flash.capacity_mismatch")
    );
    // 04 扩展地址写到 0x10000 之后
    assert_eq!(
        grove(&ihex(&[(0, &[0x0c, 0x94]), (0x10000, &[1])])),
        Some("flash.capacity_mismatch")
    );
    // 以下行为不变：未裁剪 Optiboot 的 with_bootloader.hex、HEX 损坏、缺少复位向量
    assert_eq!(
        grove(&ihex(&[(0, &app), (0x7e00, &boot)])),
        Some("arduino.image_invalid")
    );
    let mut corrupt = ihex(&[(0, &big)]);
    corrupt[10] = if corrupt[10] == b'0' { b'1' } else { b'0' };
    assert_eq!(grove(&corrupt), Some("arduino.image_invalid"));
    assert_eq!(
        grove(&ihex(&[(0x100, &big)])),
        Some("arduino.image_invalid")
    );
    assert_eq!(
        grove(b":020000000C945E\n:00000001FF\n:00000001FF"),
        Some("arduino.image_invalid")
    );
}
#[test]
fn wio_oversize_bin_is_capacity_mismatch_but_bad_vector_stays_image_invalid() {
    let wio = |len: usize, valid: bool| {
        let mut bin = vec![0x31; len];
        if valid {
            bin[..4].copy_from_slice(&0x20030000u32.to_le_bytes());
            bin[4..8].copy_from_slice(&0x4101u32.to_le_bytes());
        }
        code(Image::parse(Board::Wio, &bin))
    };
    assert_eq!(wio(0x7c000, true), None);
    assert_eq!(wio(0x7c001, true), Some("flash.capacity_mismatch"));
    assert_eq!(wio(1024 * 1024, true), Some("flash.capacity_mismatch"));
    assert_eq!(wio(0x7c001, false), Some("arduino.image_invalid"));
    // 不足 8 字节连向量表都放不下
    assert_eq!(wio(7, false), Some("arduino.image_invalid"));
}
