package flash

import (
	"bytes"
	"encoding/json"
	"errors"
	"os"
	"strings"
	"testing"
)

func TestSharedPlans(t *testing.T) {
	data, err := os.ReadFile("testdata/plans.json")
	if err != nil {
		t.Fatal(err)
	}
	var fixtures struct {
		Base  map[string]any
		Cases []struct {
			Name  string
			Patch map[string]any
			Ok    bool
			Bytes int
		}
	}
	if err = json.Unmarshal(data, &fixtures); err != nil {
		t.Fatal(err)
	}
	for _, c := range fixtures.Cases {
		t.Run(c.Name, func(t *testing.T) {
			input := map[string]any{}
			for k, v := range fixtures.Base {
				input[k] = v
			}
			for k, v := range c.Patch {
				input[k] = v
			}
			data, _ := json.Marshal(input)
			m, err := DecodeManifest(data)
			if (err == nil) != c.Ok {
				t.Fatalf("unexpected outcome: %v", err)
			}
			if c.Ok {
				p, err := BuildPlan(m)
				if err != nil || p.WriteBytes != c.Bytes {
					t.Fatalf("%+v, %v", p, err)
				}
			}
		})
	}
}
// TestSerialJsonV2Protocol：当前硬件固件回报 serial-json-v2，必须和 Muse 存量 v1 一起放行。
// 未知协议继续拒绝，避免写参声明被任意字符串绕过。
func TestSerialJsonV2Protocol(t *testing.T) {
	base := map[string]any{
		"version": 1, "target": "esp-idf/wio-tracker-l2", "format": "esp32s3-factory-bin",
		"address": 0, "sizeBytes": 196608, "sha256": strings.Repeat("a", 64),
		"baud": 115200, "writePolicy": "full-image", "erasePolicy": "touched-sectors",
		"post_flash_config": map[string]any{
			"protocol": "serial-json-v1", "app_id": "watcher-sdk-test", "schema_version": 1, "baud_rate": 115200,
		},
		"precheck_fields": []any{map[string]any{"key": "wifi_ssid", "name": "Wi-Fi", "type": "string", "required": true}},
	}
	config := base["post_flash_config"].(map[string]any)
	for _, protocol := range []string{"serial-json-v1", "serial-json-v2"} {
		config["protocol"] = protocol
		raw, err := json.Marshal(base)
		if err != nil {
			t.Fatal(err)
		}
		if _, err = DecodeManifest(raw); err != nil {
			t.Fatalf("%s rejected: %v", protocol, err)
		}
	}
	config["protocol"] = "serial-json-v3"
	raw, err := json.Marshal(base)
	if err != nil {
		t.Fatal(err)
	}
	if _, err = DecodeManifest(raw); err == nil {
		t.Fatal("serial-json-v3 accepted")
	}
}

func TestDescribeRejectsForeignImage(t *testing.T) {
	if _, err := DescribeTarget("esp-idf/sensecap-watcher", "", bytes.NewReader(make([]byte, 64)), 3000000); err == nil {
		t.Fatal("accepted arbitrary data")
	}
}

func TestOfflineFailuresAreTyped(t *testing.T) {
	for _, tc := range []struct {
		name, code string
		run        func() error
	}{
		{"plan", "manifest.invalid", func() error { _, e := BuildPlan(Manifest{}); return e }},
		{"deploy", "manifest.invalid", func() error { _, e := ReadDeployment([]byte("{")); return e }},
		{"decode", "manifest.invalid", func() error { _, e := DecodeManifest([]byte(`{"version":1,"not-a-public-field":true}`)); return e }},
		{"target", "manifest.invalid", func() error { _, e := LookupTarget("unknown"); return e }},
		{"image", "image.factory_layout_mismatch", func() error { _, e := DescribeTarget("esp/esp32s3", "", bytes.NewReader([]byte{0}), 0); return e }},
	} {
		t.Run(tc.name, func(t *testing.T) {
			var failure *FlashError
			if err := tc.run(); !errors.As(err, &failure) || failure.Code != tc.code || failure.Stage != "prepare" {
				t.Fatalf("unexpected offline failure: %v", err)
			}
		})
	}
}

// TestOversizeImageIsCapacityMismatch：镜像超出板型布局是「设备放不下」（flash.capacity_mismatch），
// 其余非法 manifest 仍是 manifest.invalid；Hub 依据这两个码展示不同文案，不能混用。
func TestOversizeImageIsCapacityMismatch(t *testing.T) {
	for _, profile := range Targets() {
		base := Manifest{Version: 1, Target: profile.ID, Format: profile.Format, SHA256: strings.Repeat("a", 64), Baud: profile.DefaultBaud, WritePolicy: "full-image", ErasePolicy: "touched-sectors"}
		with := func(patch func(*Manifest)) Manifest { m := base; patch(&m); return m }
		for _, tc := range []struct {
			name, code string
			m          Manifest
		}{
			{"整包超出 1 字节", "flash.capacity_mismatch", with(func(m *Manifest) { m.SizeBytes = profile.LayoutBytes + 1 })},
			{"33MiB 整包", "flash.capacity_mismatch", with(func(m *Manifest) { m.SizeBytes = 33 << 20 })},
			{"对齐地址但越界", "flash.capacity_mismatch", with(func(m *Manifest) { m.Address = 4096; m.SizeBytes = profile.LayoutBytes })},
			{"恰好等于上限", "", with(func(m *Manifest) { m.SizeBytes = profile.LayoutBytes })},
			{"地址未对齐", "manifest.invalid", with(func(m *Manifest) { m.Address = 100; m.SizeBytes = profile.LayoutBytes })},
			{"过小", "manifest.invalid", with(func(m *Manifest) { m.SizeBytes = 23 })},
			{"超出且 sha 非法", "manifest.invalid", with(func(m *Manifest) { m.SizeBytes = profile.LayoutBytes + 1; m.SHA256 = "x" })},
			{"超出且波特率非法", "manifest.invalid", with(func(m *Manifest) { m.SizeBytes = profile.LayoutBytes + 1; m.Baud = 12345 })},
		} {
			t.Run(profile.ID+"/"+tc.name, func(t *testing.T) {
				_, err := BuildPlan(tc.m)
				var failure *FlashError
				switch {
				case tc.code == "" && err != nil:
					t.Fatalf("应当通过却失败: %v", err)
				case tc.code != "" && (!errors.As(err, &failure) || failure.Code != tc.code || failure.Stage != "prepare"):
					t.Fatalf("期望 %s，实际 %v", tc.code, err)
				}
			})
		}
	}
}
