use super::*;
use std::io::Write;
fn pair() -> (Session, serialport::TTYPort) {
    let (mut a, b) = serialport::TTYPort::pair().unwrap();
    a.set_timeout(Duration::from_millis(20)).unwrap();
    (
        Session {
            port: Box::new(a),
            baud: 115200,
            usb: (0, 0),
            watcher: false,
            stub: true,
            silicon_id: 9,
            conservative: false,
            usb_jtag_enter: false,
            on_chip_usb: false,
            buffer: [0; 4096],
            pos: 0,
            end: 0,
            tx: Vec::new(),
        },
        b,
    )
}
#[test]
fn ignores_unrelated_reply_then_checks_opcode() {
    let (mut session, mut peer) = pair();
    let mut stream = vec![42, 23, 192, 192];
    for op in [8, 10] {
        let mut f = Vec::new();
        slip(&[1, op, 2, 0, 9, 0, 0, 0, 0, 0], &mut f);
        stream.extend(f);
    }
    peer.write_all(&stream).unwrap();
    let (value, body) = session
        .cmd(10, &words(&[123]), 0, Duration::from_secs(1))
        .unwrap();
    assert_eq!(value, 9);
    assert!(body.is_empty());
}
#[test]
fn rejects_invalid_and_truncated_escapes() {
    for bytes in [[192, 219, 17, 192], [192, 17, 219, 192]] {
        let (mut s, mut peer) = pair();
        peer.write_all(&bytes).unwrap();
        assert!(s.packet(Instant::now() + Duration::from_secs(1)).is_err());
    }
}
#[test]
fn buffered_packets_survive_read_boundaries() {
    let (mut s, mut peer) = pair();
    peer.write_all(&[192, 219, 220, 219, 221, 192, 192, 6, 192])
        .unwrap();
    assert_eq!(
        s.packet(Instant::now() + Duration::from_secs(1)).unwrap(),
        [192, 219]
    );
    assert_eq!(
        s.packet(Instant::now() + Duration::from_secs(1)).unwrap(),
        [6]
    );
    assert!(s
        .packet(Instant::now() + Duration::from_millis(15))
        .is_err());
}

#[test]
fn only_an_explicit_stub_checksum_rejection_retries_the_same_data_packet() {
    use crate::{chip::Chip, execute::write_chunk, image::Chunk};
    use std::io::Read;
    let (session, mut peer) = pair();
    let mut chip = Chip {
        revision: None,
        wire: session,
        identity: (0, 0),
        capacity: 1 << 24,
        block: 1024,
        connection_retries: 0,
    };
    let chunk = Chunk {
        offset: 4096,
        flash_offset: 4096,
        len: 24,
        compressed: vec![1, 2, 3, 4],
    };
    for (op, status) in [(0x10, 0), (0x11, 0xc1), (0x11, 0), (0x12, 0)] {
        let mut frame = Vec::new();
        slip(&[1, op, 2, 0, 0, 0, 0, 0, status, 0], &mut frame);
        peer.write_all(&frame).unwrap();
    }
    let (mut budget, mut retries) = (1, 0);
    use std::{cell::Cell, rc::Rc};
    let observed = Rc::new(Cell::new(false));
    let flag = Rc::clone(&observed);
    crate::diagnostics::observe(
        Some(Rc::new(move |e| {
            assert_eq!(
                (e.level, e.stage, e.code, e.address),
                ("warn", "write", "write.frame_retry", Some(4096))
            );
            assert!(e.message.contains("frame 0"));
            flag.set(true);
        })),
        || write_chunk(&mut chip, &chunk, &mut budget, &mut retries),
    )
    .unwrap();
    assert!(observed.get());
    assert_eq!((budget, retries), (0, 1));
    let mut bytes = Vec::new();
    let mut buf = [0; 1024];
    peer.set_timeout(Duration::from_millis(20)).unwrap();
    while let Ok(n) = peer.read(&mut buf) {
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&buf[..n]);
    }
    let frames: Vec<_> = bytes
        .split(|b| *b == 192)
        .filter(|f| !f.is_empty())
        .collect();
    assert_eq!(
        frames.iter().map(|f| f[1]).collect::<Vec<_>>(),
        [0x10, 0x11, 0x11, 0x12]
    );
    assert_eq!(frames[1], frames[2]);
    for (op, code, stub) in [(0x11, 0xc0, true), (0x11, 0xc1, false), (0x07, 0xc1, true)] {
        assert!(!parse_reply(op, &[1, op, 2, 0, 0, 0, 0, 0, code, 0], stub)
            .unwrap_err()
            .is::<RejectedChecksum>());
    }
}

#[test]
fn read_stream_rejects_wrong_packet_size_and_digest() {
    use crate::{chip::Chip, read::receive};
    use md5::{Digest, Md5};

    let data = [0xc0, 0xdb, 0x42];
    for (packet, digest, expected_error) in [
        (data.as_slice(), Md5::digest(data).to_vec(), None),
        (
            &data[..2],
            vec![0; 16],
            Some("incorrect read packet length"),
        ),
        (
            data.as_slice(),
            vec![0; 16],
            Some("read stream digest mismatch"),
        ),
    ] {
        let (session, mut peer) = pair();
        let mut chip = Chip {
            revision: None,
            wire: session,
            identity: (0, 0),
            capacity: 1 << 24,
            block: 1024,
            connection_retries: 0,
        };
        let mut frame = Vec::new();
        for payload in [&[1, 0xd2, 2, 0, 0, 0, 0, 0, 0, 0][..], packet, &digest] {
            slip(payload, &mut frame);
            peer.write_all(&frame).unwrap();
        }
        let result = receive(&mut chip, 4096, data.len(), 512);
        if let Some(message) = expected_error {
            assert!(result.unwrap_err().to_string().contains(message));
        } else {
            assert_eq!(result.unwrap(), data);
        }
    }
}

#[test]
fn checksum_retries_stop_when_the_frame_budget_is_exhausted() {
    use crate::{chip::Chip, execute::write_chunk, image::Chunk};

    let (session, mut peer) = pair();
    let mut chip = Chip {
        revision: None,
        wire: session,
        identity: (0, 0),
        capacity: 1 << 24,
        block: 1024,
        connection_retries: 0,
    };
    let chunk = Chunk {
        offset: 4096,
        flash_offset: 4096,
        len: 24,
        compressed: vec![1, 2, 3, 4],
    };
    let mut frame = Vec::new();
    for (op, status) in [(0x10, 0), (0x11, 0xc1), (0x11, 0xc1)] {
        slip(&[1, op, 2, 0, 0, 0, 0, 0, status, 0], &mut frame);
        peer.write_all(&frame).unwrap();
    }
    let (mut budget, mut retries) = (1, 0);
    let err = write_chunk(&mut chip, &chunk, &mut budget, &mut retries).unwrap_err();
    assert!(err.is::<RejectedChecksum>());
    assert_eq!((budget, retries), (0, 1));
}
