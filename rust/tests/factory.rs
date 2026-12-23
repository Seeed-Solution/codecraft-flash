use mcu_esptool::{image, plan};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
fn manifest() -> Value {
    json!({"version":1,"target":"esp-idf/wio-tracker-l2","format":"esp32s3-factory-bin","address":0,"sizeBytes":196608,"sha256":"a".repeat(64),"baud":115200,"writePolicy":"full-image","erasePolicy":"touched-sectors"})
}
#[test]
fn invalid_advanced_parameters() {
    for (key, value) in [
        ("blockBytes", json!(512)),
        ("rangeBytes", json!(65535)),
        ("maxRetries", json!(4)),
        // 非 0 地址已合法；此处用未对齐地址仍应拒绝
        ("address", json!(100)),
        ("variant", json!("")),
        ("baud", json!(3000000)),
        ("ranges", json!([])),
        ("sha256", json!("A".repeat(64))),
    ] {
        let mut m = manifest();
        m[key] = value;
        assert!(
            plan::parse(&serde_json::to_vec(&m).unwrap()).is_err(),
            "{key}"
        );
    }
}
#[test]
fn bounded_ranges() {
    for ranges in [
        json!([{"offset":0,"length":2}]),
        json!([{"offset":0,"length":8192},{"offset":4096,"length":4096}]),
        json!([{"offset":4097,"length":4096}]),
        json!([{"offset":0,"length":4294967295u64}]),
    ] {
        let mut m = manifest();
        m["writePolicy"] = json!("selected-ranges");
        m["ranges"] = ranges;
        assert!(plan::parse(&serde_json::to_vec(&m).unwrap()).is_err());
    }
}
#[test]
fn provision_declarations() {
    let mut m = manifest();
    m["post_flash_config"] =
        json!({"app_id":"test","protocol":"serial-json-v1","schema_version":1,"baud_rate":115200});
    m["precheck_fields"] = json!([{"key":"token","name":"token","type":"string","required":true}]);
    assert!(plan::parse(&serde_json::to_vec(&m).unwrap()).is_ok());
    m["precheck_fields"][0]["key"] = json!("constructor");
    assert!(plan::parse(&serde_json::to_vec(&m).unwrap()).is_err());
}

#[test]
fn accept_serial_json_v2_and_reject_unknown_protocol() {
    // 当前硬件固件回报 serial-json-v2，清单必须放行；v1 仍是 Muse 存量。
    // 未知协议继续拒绝，避免写参声明被任意字符串绕过。
    let mut m = manifest();
    m["post_flash_config"] =
        json!({"app_id":"test","protocol":"serial-json-v2","schema_version":1,"baud_rate":115200});
    m["precheck_fields"] = json!([{"key":"token","name":"token","type":"string","required":true}]);
    assert!(plan::parse(&serde_json::to_vec(&m).unwrap()).is_ok());
    m["post_flash_config"]["protocol"] = json!("serial-json-v1");
    assert!(plan::parse(&serde_json::to_vec(&m).unwrap()).is_ok());
    m["post_flash_config"]["protocol"] = json!("serial-json-v3");
    assert!(plan::parse(&serde_json::to_vec(&m).unwrap()).is_err());
}
#[test]
fn validate_before_open() {
    let mut m = manifest();
    let data = vec![0u8; 196608];
    m["sha256"] = json!(hex::encode(Sha256::digest(&data)));
    let p = plan::parse(&serde_json::to_vec(&m).unwrap()).unwrap();
    let mut file = std::env::temp_dir();
    file.push(format!("invalid-factory-{}.bin", std::process::id()));
    std::fs::write(&file, data).unwrap();
    let err = image::load(&file, &p).unwrap_err().to_string();
    // 缺省 full-image @0：厂测布局分码 / 文案
    assert!(
        err.contains("factory") || err.contains("bootloader") || err.contains("layout"),
        "{err}"
    );
    std::fs::remove_file(file).unwrap();
}

#[test]
fn reject_bad_release_or_hub_before_serial_io() {
    let hub: Value =
        serde_json::from_slice(include_bytes!("../../examples/watcher-deployment.json")).unwrap();
    let config = &hub["deployment"]["blocks"][0]["config"];
    for (key, value) in [
        ("full_flash", json!(true)),
        // 扇区对齐的非 0 地址已合法；未对齐仍应拒绝
        ("flash_address", json!("0x100")),
        ("firmware_size", json!("0012")),
        ("erase_policy", json!("chip")),
        ("mcu_target", json!("esp-idf/wio-tracker-l2")),
    ] {
        let mut c = config.clone();
        c[key] = value;
        assert!(plan::parse(
            &serde_json::to_vec(&json!({"type":"flash-firmware","config":c})).unwrap()
        )
        .is_err());
    }
    let block = hub["deployment"]["blocks"][0].clone();
    assert!(plan::parse(
        &serde_json::to_vec(&json!({"deployment":{"blocks":[block.clone(),block]}})).unwrap()
    )
    .is_err());
    assert!(plan::parse(
        br#"{"kind":"firmware-release","target":"esp-idf/wio-tracker-l2","layout":{}}"#
    )
    .is_err());
}
#[test]
fn range_export_rejects_out_of_bounds_and_existing_output_before_uart() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("preserve");
    std::fs::write(&file, b"existing").unwrap();
    for (address, size, baud) in [
        (usize::MAX, 1, None),
        (0, 0, None),
        (0, 1, Some(3000000)),
        (0, 4096, None),
    ] {
        assert!(mcu_esptool::read::export(
            "missing-port",
            "esp-idf/wio-tracker-l2",
            address,
            size,
            baud,
            &file
        )
        .is_err());
    }
    assert_eq!(std::fs::read(file).unwrap(), b"existing");
}

#[test]
fn reject_corrupt_field_metadata_and_partial_declarations() {
    let mut m = manifest();
    let spec =
        json!({"app_id":"test","protocol":"serial-json-v1","schema_version":1,"baud_rate":115200});
    let field = json!({"key":"field","name":"Field","type":"integer","default":42});
    let valid = |m: &Value| plan::parse(&serde_json::to_vec(m).unwrap()).is_ok();
    m["post_flash_config"] = spec.clone();
    assert!(!valid(&m));
    m["precheck_fields"] = json!([field.clone()]);
    assert!(valid(&m));
    // Hub v1.2：可选 tooltip 合法；未知 Field 键仍被 deny_unknown_fields 拒绝
    let mut with_tooltip = m.clone();
    with_tooltip["precheck_fields"][0]["tooltip"] = json!("hint");
    assert!(valid(&with_tooltip));
    let mut unknown_key = m.clone();
    unknown_key["precheck_fields"][0]["info"] = json!("legacy");
    assert!(!valid(&unknown_key));
    for (k, v) in [
        ("app_id", json!("")),
        ("app_id", json!("a b")),
        ("protocol", json!("other")),
        ("schema_version", json!(0)),
        ("baud_rate", json!(9599)),
    ] {
        let mut a = m.clone();
        a["post_flash_config"][k] = v;
        assert!(!valid(&a));
    }
    for (k, v) in [
        ("name", json!("  ")),
        ("key", json!("")),
        ("key", json!("9a")),
        ("key", json!("has.dot")),
        ("type", json!("boolean")),
        ("default", json!(1.5)),
        ("default", json!(9007199254740992i64)),
        ("default", json!("42")),
        ("secret", json!(true)),
    ] {
        let mut a = m.clone();
        a["precheck_fields"][0][k] = v;
        assert!(!valid(&a));
    }
    m["precheck_fields"] = json!([field.clone(), field.clone()]);
    assert!(!valid(&m));
    m["precheck_fields"] = json!([]);
    assert!(!valid(&m));
    m.as_object_mut().unwrap().remove("post_flash_config");
    assert!(!valid(&m));
}
#[test]
fn invalid_input_types_and_numeric_normalization() {
    let valid = |m: &Value| plan::parse(&serde_json::to_vec(m).unwrap()).is_ok();
    for (k, v) in [
        ("target", json!("unknown")),
        ("sizeBytes", json!(0)),
        ("sizeBytes", json!(67108864)),
        ("format", json!("elf")),
        ("version", json!(2)),
        ("erasePolicy", json!("chip")),
        ("maxRetries", Value::Null),
        ("unexpected", json!(1)),
        ("sha256", json!("x".repeat(64))),
        ("sizeBytes", json!(100.1)),
    ] {
        let mut m = manifest();
        m[k] = v;
        assert!(!valid(&m));
    }
    let mut m = manifest();
    m["baud"] = json!(115200.0);
    assert!(valid(&m));
}
// 镜像超出板型布局 = 设备放不下 → flash.capacity_mismatch；其它非法 manifest 仍是 manifest.invalid。
#[test]
fn oversize_image_is_capacity_mismatch() {
    // wio-tracker-l2 的布局上限为 16 MiB（与 sizeBytes=67108864 被拒的用例同一目标）
    let layout = 16 * 1024 * 1024u64;
    let code = |patch: &[(&str, Value)]| -> Option<&'static str> {
        let mut m = manifest();
        for (k, v) in patch {
            m[*k] = v.clone();
        }
        plan::parse(&serde_json::to_vec(&m).unwrap())
            .err()
            .map(|e| e.code)
    };
    assert_eq!(code(&[("sizeBytes", json!(layout))]), None);
    assert_eq!(
        code(&[("sizeBytes", json!(layout + 1))]),
        Some("flash.capacity_mismatch")
    );
    assert_eq!(
        code(&[("sizeBytes", json!(33u64 << 20))]),
        Some("flash.capacity_mismatch")
    );
    assert_eq!(
        code(&[("address", json!(4096)), ("sizeBytes", json!(layout))]),
        Some("flash.capacity_mismatch")
    );
    // 以下都不是「放不下」，必须继续是 manifest.invalid
    for patch in [
        vec![("address", json!(100)), ("sizeBytes", json!(layout))],
        vec![("sizeBytes", json!(23))],
        vec![
            ("sizeBytes", json!(layout + 1)),
            ("sha256", json!("x".repeat(64))),
        ],
        vec![("sizeBytes", json!(layout + 1)), ("baud", json!(12345))],
    ] {
        assert_eq!(code(&patch), Some("manifest.invalid"), "{patch:?}");
    }
}
#[test]
fn archived_and_current_factory_release() {
    for v in [1, 2] {
        let rel = json!({"kind":"firmware-release","target":"esp-idf/wio-tracker-l2","schema_version":v,"format":"bin","purpose":"factory","image":{"size":70000,"sha256":"a".repeat(64)},"layout":{"chip":"esp32s3","format":"bin","purpose":"factory","address_space":"flash","base_address":0,"flash_capacity":16777216,"write_range":{"start":0,"end":70000}}});
        assert!(plan::parse(&serde_json::to_vec(&rel).unwrap()).is_ok());
        for (k, x) in [
            ("format", json!("elf")),
            ("purpose", json!("ota")),
            ("address_space", json!("ram")),
            ("base_address", json!(4096)),
            ("flash_capacity", json!(8388608)),
            ("chip", json!("esp32")),
        ] {
            let mut bad = rel.clone();
            bad["layout"][k] = x;
            assert!(plan::parse(&serde_json::to_vec(&bad).unwrap()).is_err());
        }
    }
}

#[test]
fn native_write_override_preserves_shared_manifest_limits() {
    let base = plan::parse(&serde_json::to_vec(&manifest()).unwrap()).unwrap();
    for size in [1024, 2048, 4096, 8192, 16384] {
        let overridden = base.clone().with_native_write_block(size).unwrap();
        assert_eq!(
            serde_json::to_value(overridden).unwrap()["blockBytes"],
            size
        );
    }
    assert!(base.clone().with_native_write_block(32768).is_err());
    assert!(base.with_native_write_block(0).is_err());
    for size in [8192, 16384] {
        let mut undeployable = manifest();
        undeployable["blockBytes"] = json!(size);
        assert!(plan::parse(&serde_json::to_vec(&undeployable).unwrap()).is_err());
    }
}

#[test]
fn read_packet_overrides_are_host_only_and_bounded() {
    let base = plan::parse(&serde_json::to_vec(&manifest()).unwrap()).unwrap();
    let shared = serde_json::to_value(&base).unwrap();
    for n in [128, 256, 512, 1024, 2048, 4096] {
        let adjusted = base.clone().with_native_read_block(n).unwrap();
        assert_eq!(serde_json::to_value(adjusted).unwrap(), shared);
    }
    for n in [0, 64, 768, 8192] {
        assert!(base.clone().with_native_read_block(n).is_err());
    }
}
