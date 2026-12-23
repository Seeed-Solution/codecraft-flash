//go:build cgo && !js

package flash

import (
	"bytes"
	"context"
	"encoding/binary"
	"errors"
	"fmt"
	"strings"
	"testing"
)

func TestArduinoNativeInspectAndPreflight(t *testing.T) {
	image := []byte(":020000000C945E\n:00000001FF\n")
	p, err := InspectArduino(context.Background(), GroveBeginnerKit, bytes.NewReader(image))
	if err != nil || p.Status != "validated" || p.FirmwareBytes != 2 || p.BlockBytes != 128 || p.Backend != "rust-native" {
		t.Fatalf("inspect: %+v %v", p, err)
	}
	for _, board := range []ArduinoTarget{GroveBeginnerKit, WioTerminal} {
		_, err := FlashArduino(context.Background(), board, bytes.NewBufferString(":00000001FF"), ArduinoOptions{Port: "unused", OnLog: func(LogEvent) {}})
		var detail *FlashError
		if !errors.As(err, &detail) || detail.Code != "arduino.image_invalid" || detail.Stage != "prepare" {
			t.Fatalf("%s preflight: %v", board, err)
		}
	}
}

// groveHex 生成 0~size 连续数据的 Intel HEX（每行 16 字节，跨 64 KiB 时插入 04 记录）。
func groveHex(size int) []byte {
	record := func(kind byte, addr uint16, data []byte) string {
		r := append([]byte{byte(len(data)), byte(addr >> 8), byte(addr), kind}, data...)
		var sum byte
		for _, b := range r {
			sum += b
		}
		return fmt.Sprintf(":%X\n", append(r, -sum))
	}
	var out strings.Builder
	upper := 0
	for at := 0; at < size; at += 16 {
		if at>>16 != upper {
			upper = at >> 16
			out.WriteString(record(4, 0, binary.BigEndian.AppendUint16(nil, uint16(upper))))
		}
		out.WriteString(record(0, uint16(at), bytes.Repeat([]byte{0x0c}, min(16, size-at))))
	}
	out.WriteString(record(1, 0, nil))
	return []byte(out.String())
}

// TestArduinoOversizeIsCapacityMismatch：超出板子 Flash 的合法镜像返回 flash.capacity_mismatch，
// Hub 才会提示「设备存储空间不足」；HEX 损坏等包问题仍是 arduino.image_invalid。
func TestArduinoOversizeIsCapacityMismatch(t *testing.T) {
	wio := func(size int) []byte {
		bin := bytes.Repeat([]byte{0x31}, size)
		binary.LittleEndian.PutUint32(bin[0:], 0x20030000)
		binary.LittleEndian.PutUint32(bin[4:], 0x4101)
		return bin
	}
	for _, tc := range []struct {
		name, code string
		board      ArduinoTarget
		image      []byte
	}{
		{"Grove 应用区写满", "", GroveBeginnerKit, groveHex(0x7e00)},
		{"Grove 64KiB", "flash.capacity_mismatch", GroveBeginnerKit, groveHex(64 * 1024)},
		{"Grove 32KiB+1", "flash.capacity_mismatch", GroveBeginnerKit, groveHex(0x8000 + 1)},
		{"Grove 只多出引导区", "arduino.image_invalid", GroveBeginnerKit, groveHex(0x8000)},
		{"Wio 应用区写满", "", WioTerminal, wio(0x7c000)},
		{"Wio 超出应用区", "flash.capacity_mismatch", WioTerminal, wio(0x7c000 + 1)},
	} {
		t.Run(tc.name, func(t *testing.T) {
			_, err := InspectArduino(context.Background(), tc.board, bytes.NewReader(tc.image))
			var detail *FlashError
			switch {
			case tc.code == "" && err != nil:
				t.Fatalf("应当通过却失败: %v", err)
			case tc.code != "" && (!errors.As(err, &detail) || detail.Code != tc.code || detail.Stage != "prepare"):
				t.Fatalf("期望 %s/prepare，实际 %+v", tc.code, err)
			}
		})
	}
}
