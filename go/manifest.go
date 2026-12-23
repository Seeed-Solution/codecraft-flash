// Package flash describes MCU factory images and builds an explicit deployment plan.
package flash

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io"
	"math"
	"regexp"
	"slices"
	"strings"
)

type Region struct {
	Offset int `json:"offset"`
	Length int `json:"length"`
}
type EraseRange struct {
	Region
	EraseEnd int `json:"eraseEnd"`
}
type Provision struct {
	Protocol      string `json:"protocol"`
	AppID         string `json:"app_id"`
	SchemaVersion int    `json:"schema_version"`
	BaudRate      int    `json:"baud_rate"`
}
// Field 描述烧录后应用配置表单项；未知键由 DecodeManifest 白名单拒绝。
type Field struct {
	Key      string `json:"key"`
	Name     string `json:"name"`
	Type     string `json:"type"`
	Secret   bool   `json:"secret,omitempty"`
	Required bool   `json:"required,omitempty"`
	Default  any    `json:"default,omitempty"`
	// Tooltip 为 Hub v1.2 可选 UI 提示文案，仅展示、不参与下发校验逻辑。
	Tooltip string `json:"tooltip,omitempty"`
	// MaxBytes / Minimum / Maximum：硬件 app-config 约束，Hub 透传给前端表单。
	MaxBytes *int `json:"max_bytes,omitempty"`
	Minimum  *int `json:"minimum,omitempty"`
	Maximum  *int `json:"maximum,omitempty"`
}
type Manifest struct {
	Variant         string     `json:"variant,omitempty"`
	Version         int        `json:"version"`
	Target          string     `json:"target"`
	Format          string     `json:"format"`
	Address         int        `json:"address"`
	SizeBytes       int        `json:"sizeBytes"`
	SHA256          string     `json:"sha256"`
	Baud            int        `json:"baud"`
	WritePolicy     string     `json:"writePolicy"`
	ErasePolicy     string     `json:"erasePolicy"`
	UpgradeRanges   []Region   `json:"upgradeRanges,omitempty"`
	Ranges          []Region   `json:"ranges,omitempty"`
	RangeBytes      *int       `json:"rangeBytes,omitempty"`
	BlockBytes      *int       `json:"blockBytes,omitempty"`
	MaxRetries      *int       `json:"maxRetries,omitempty"`
	PostFlashConfig *Provision `json:"post_flash_config,omitempty"`
	PrecheckFields  []Field    `json:"precheck_fields,omitempty"`
}
type Plan struct {
	Target      string       `json:"target"`
	Variant     string       `json:"variant,omitempty"`
	Address     int          `json:"address"`
	SizeBytes   int          `json:"sizeBytes"`
	Baud        int          `json:"baud"`
	SHA256      string       `json:"sha256"`
	WritePolicy string       `json:"writePolicy"`
	WriteBytes  int          `json:"writeBytes"`
	RangeBytes  int          `json:"rangeBytes"`
	BlockBytes  int          `json:"blockBytes"`
	MaxRetries  int          `json:"maxRetries"`
	Ranges      []EraseRange `json:"ranges"`
}

func DescribeTarget(target, variant string, image io.Reader, baud int) (Manifest, error) {
	profile, err := LookupTarget(target)
	if err != nil {
		return Manifest{}, err
	}
	if profile.Driver != "esp-rom" {
		return Manifest{}, invalidManifest("target has no ESP ROM adapter")
	}
	if baud == 0 {
		baud = profile.DefaultBaud
	}
	if image == nil {
		return Manifest{}, hostError("image.invalid", "prepare", "Missing firmware image", nil)
	}
	data, err := io.ReadAll(io.LimitReader(image, int64(profile.LayoutBytes)+1))
	if err != nil {
		return Manifest{}, hostError("image.invalid", "prepare", "Could not read the firmware image", err)
	}
	if len(data) > profile.LayoutBytes || !hasFactoryLayout(data, profile) {
		// 与 Rust/Web 分码对齐：厂测布局失败单独码，便于主机区分回退与硬错误。
		return Manifest{}, hostError("image.factory_layout_mismatch", "prepare", "Expected a complete target-matched ESP image with bootloader, partition table and application", nil)
	}
	digest := sha256.Sum256(data)
	m := Manifest{Version: 1, Target: target, Variant: variant, Format: profile.Format, SizeBytes: len(data), SHA256: hex.EncodeToString(digest[:]), Baud: baud, WritePolicy: "full-image", ErasePolicy: "touched-sectors"}
	_, err = BuildPlan(m)
	return m, err
}

// checkKeys enforces case-sensitive names and JSON presence before unmarshalling into Go structs.
func checkKeys(input any, required, optional string) (map[string]any, error) {
	obj, ok := input.(map[string]any)
	if !ok {
		return nil, invalidManifest("expected object")
	}
	names := map[string]bool{}
	for _, key := range strings.Fields(required) {
		if obj[key] == nil {
			return nil, invalidManifest("missing field " + key)
		}
		names[key] = true
	}
	for _, key := range strings.Fields(optional) {
		names[key] = true
	}
	for key, v := range obj {
		if !names[key] || v == nil {
			return nil, invalidManifest("unknown or invalid manifest field")
		}
	}
	return obj, nil
}

// DecodeManifest accepts a JSON object and performs the same value checks as the Web reader.
func DecodeManifest(data []byte) (Manifest, error) {
	var input any
	if err := json.Unmarshal(data, &input); err != nil {
		return Manifest{}, hostError("manifest.invalid", "prepare", "Invalid manifest JSON", err)
	}
	obj, err := checkKeys(input, "version target format address sizeBytes sha256 baud writePolicy erasePolicy", "variant ranges upgradeRanges rangeBytes blockBytes maxRetries post_flash_config precheck_fields")
	if err != nil {
		return Manifest{}, err
	}
	if v, present := obj["variant"]; present && v == "" {
		return Manifest{}, invalidManifest("empty board variant")
	}
	if spec, ok := obj["post_flash_config"]; ok {
		if _, err = checkKeys(spec, "protocol app_id schema_version baud_rate", ""); err != nil {
			return Manifest{}, err
		}
	}
	for _, list := range []struct{ key, required, optional string }{
		{"ranges", "offset length", ""}, {"upgradeRanges", "offset length", ""}, {"precheck_fields", "key name type", "required secret default tooltip max_bytes minimum maximum"},
	} {
		raw, ok := obj[list.key]
		if !ok {
			continue
		}
		items, ok := raw.([]any)
		if !ok {
			return Manifest{}, invalidManifest(list.key + " must be an array")
		}
		for _, item := range items {
			if _, err = checkKeys(item, list.required, list.optional); err != nil {
				return Manifest{}, err
			}
		}
	}
	// JS parses numerically integral JSON such as 2e6 as integers too.
	normalized, err := json.Marshal(obj)
	if err != nil {
		return Manifest{}, hostError("manifest.invalid", "prepare", "Invalid manifest fields", err)
	}
	var m Manifest
	if err = json.Unmarshal(normalized, &m); err != nil {
		return Manifest{}, hostError("manifest.invalid", "prepare", "Invalid manifest fields", err)
	}
	plan, err := BuildPlan(m)
	if err != nil {
		return Manifest{}, err
	}
	// BuildPlan 会缺省补 variant；回写到 Manifest，调用方读到的与 Plan 一致。
	m.Variant = plan.Variant
	return m, nil
}

func option(v *int, fallback int) int {
	if v != nil {
		return *v
	}
	return fallback
}

var hexDigest = regexp.MustCompile("^[0-9a-f]{64}$")
var appID = regexp.MustCompile("^[A-Za-z0-9_.-]{1,96}$")
var fieldKey = regexp.MustCompile("^[A-Za-z][A-Za-z0-9_]{0,63}$")

// supportedConfigProtocol 接受 Muse 存量 v1，以及当前硬件固件的 v2。
func supportedConfigProtocol(protocol string) bool {
	return protocol == "serial-json-v1" || protocol == "serial-json-v2"
}

func validateConfig(m Manifest) error {
	p := m.PostFlashConfig
	if p == nil && m.PrecheckFields == nil {
		return nil
	}
	if p == nil || !supportedConfigProtocol(p.Protocol) || !appID.MatchString(p.AppID) || p.SchemaVersion < 1 || p.SchemaVersion > 65535 || p.BaudRate < 9600 || p.BaudRate > 921600 || len(m.PrecheckFields) < 1 || len(m.PrecheckFields) > 64 {
		return invalidManifest("invalid provisioning declaration")
	}
	seen := map[string]bool{"prototype": true, "constructor": true}
	for _, f := range m.PrecheckFields {
		if seen[f.Key] || !fieldKey.MatchString(f.Key) || strings.TrimSpace(f.Name) == "" || (f.Type != "string" && f.Type != "integer") {
			return invalidManifest("invalid configuration field")
		}
		seen[f.Key] = true
		if f.Default != nil {
			b, err := json.Marshal(f.Default)
			if err != nil || f.Secret {
				return invalidManifest("invalid public field default")
			}
			var v any
			if err = json.Unmarshal(b, &v); err != nil {
				return hostError("manifest.invalid", "prepare", "Invalid public field default", err)
			}
			switch n := v.(type) {
			case string:
				if f.Type != "string" {
					return invalidManifest("expected integer default")
				}
			case float64:
				if f.Type != "integer" || n != math.Trunc(n) || math.Abs(n) > 9007199254740991 {
					return invalidManifest("invalid integer default")
				}
			default:
				return invalidManifest("invalid default type")
			}
		}
	}
	return nil
}
func BuildPlan(m Manifest) (Plan, error) {
	profile, err := LookupTarget(m.Target)
	if err != nil {
		return Plan{}, err
	}
	// 有 variants 的板缺省补 gx（或首项），与 Web/Rust 对齐；非法值仍拒绝。
	resolved, err := profile.ResolveBoardVariant(m.Variant)
	if err != nil {
		return Plan{}, err
	}
	m.Variant = resolved
	// address=0：厂测合并包，size 落在板型布局内；address≠0：应用/分区小包，须 4KiB 对齐且不越界。
	sizeOK := false
	// exceedsLayout 表示镜像本身合法但超出板型布局（设备放不下），与「安装包损坏」区分：
	// 前者返回 flash.capacity_mismatch，Hub 才能展示「设备存储空间不足」而不是「安装包不完整」。
	exceedsLayout := false
	if m.Address == 0 {
		sizeOK = m.SizeBytes >= 24 && m.SizeBytes <= profile.LayoutBytes
		exceedsLayout = m.SizeBytes > profile.LayoutBytes
	} else {
		end := m.Address + m.SizeBytes
		sizeOK = m.Address%4096 == 0 && m.SizeBytes > 0 && end > m.Address && end <= profile.LayoutBytes
		// 地址未对齐 / size 非正 / 加法溢出仍属非法 manifest，不算容量问题。
		exceedsLayout = m.Address%4096 == 0 && m.SizeBytes > 0 && end > m.Address && end > profile.LayoutBytes
	}
	if m.Version != 1 || profile.Driver != "esp-rom" || !profile.validVariant(m.Variant) || m.Format != profile.Format || m.ErasePolicy != "touched-sectors" || !(sizeOK || exceedsLayout) || !hexDigest.MatchString(m.SHA256) || !slices.Contains(profile.Bauds, m.Baud) {
		return Plan{}, invalidManifest("unsupported or invalid image manifest")
	}
	// quick-upgrade 依赖厂测分区表，仅允许 address=0。
	if m.Address != 0 && m.WritePolicy == "quick-upgrade" {
		return Plan{}, invalidManifest("quick-upgrade requires address 0")
	}
	if err := validateConfig(m); err != nil {
		return Plan{}, err
	}
	p := Plan{Target: m.Target, Variant: m.Variant, Address: m.Address, SizeBytes: m.SizeBytes, Baud: m.Baud, SHA256: m.SHA256, WritePolicy: m.WritePolicy, RangeBytes: option(m.RangeBytes, 262144), BlockBytes: option(m.BlockBytes, 4096), MaxRetries: option(m.MaxRetries, 2)}
	switch p.RangeBytes {
	case 65536, 131072, 262144, 524288:
	default:
		return Plan{}, invalidManifest("unsupported compression range size")
	}
	switch p.BlockBytes {
	case 1024, 2048, 4096:
	default:
		return Plan{}, invalidManifest("unsupported protocol block size")
	}
	if p.MaxRetries < 0 || p.MaxRetries > 3 {
		return Plan{}, invalidManifest("invalid retry limit")
	}
	if m.UpgradeRanges != nil {
		if len(m.UpgradeRanges) == 0 || len(m.UpgradeRanges) > 256 {
			return Plan{}, invalidManifest("invalid upgrade range count")
		}
		end := 0
		for _, r := range m.UpgradeRanges {
			if r.Offset < end || r.Offset >= m.SizeBytes || r.Offset%4096 != 0 || r.Length < 4096 || r.Length%4096 != 0 || r.Length > m.SizeBytes-r.Offset {
				return Plan{}, invalidManifest("invalid upgrade sector range")
			}
			end = r.Offset + r.Length
		}
	}
	ranges := m.Ranges
	switch {
	case m.WritePolicy == "full-image" && ranges == nil:
		ranges = []Region{{0, m.SizeBytes}}
	case m.WritePolicy == "quick-upgrade" && ranges == nil && m.UpgradeRanges != nil:
		ranges = m.UpgradeRanges
	case m.WritePolicy == "selected-ranges" && len(ranges) > 0 && len(ranges) <= 256:
	default:
		return Plan{}, invalidManifest("write policy and ranges disagree")
	}
	previous := 0
	for _, r := range ranges {
		if r.Offset < previous || r.Offset%4096 != 0 || r.Offset >= m.SizeBytes || r.Length < 1 || r.Length > m.SizeBytes-r.Offset {
			return Plan{}, invalidManifest("invalid or overlapping range")
		}
		end := r.Offset + r.Length
		if end != m.SizeBytes && end%4096 != 0 {
			return Plan{}, invalidManifest("internal range must end at sector boundary")
		}
		p.Ranges = append(p.Ranges, EraseRange{r, ((end + 4095) / 4096) * 4096})
		p.WriteBytes += r.Length
		previous = end
	}
	// 其它字段全部合法，唯独镜像超出板型布局：此时才返回容量不足。
	if exceedsLayout {
		return Plan{}, hostError("flash.capacity_mismatch", "prepare", "Image exceeds the board flash layout", nil)
	}
	return p, nil
}

// DeploymentBlock produces the proposed Hub config object. The host owns upload and authentication.
func DeploymentBlock(m Manifest, sku, name, url string) (map[string]any, error) {
	if _, err := BuildPlan(m); err != nil {
		return nil, err
	}
	profile, _ := LookupTarget(m.Target)
	if name == "" {
		return nil, invalidManifest("missing image name")
	}
	if sku != "" {
		if len(profile.SKUs) > 0 && !slices.Contains(profile.SKUs, sku) {
			return nil, invalidManifest("SKU and MCU target disagree")
		}
		for _, p := range Targets() {
			if p.ID != m.Target && slices.Contains(p.SKUs, sku) {
				return nil, invalidManifest("SKU belongs to another target")
			}
		}
	}
	c := map[string]any{"mcu_target": m.Target, "flash_mode": "bin", "firmware_name": name, "firmware_size": fmt.Sprint(m.SizeBytes), "firmware_sha256": m.SHA256, "flash_address": fmt.Sprintf("%#x", m.Address), "flash_baud_rate": m.Baud, "write_policy": strings.ReplaceAll(m.WritePolicy, "-", "_"), "full_flash": false}
	if sku != "" {
		c["device_id"] = sku
	}
	if m.Variant != "" {
		c["mcu_variant"] = m.Variant
	}
	if url != "" {
		c["firmware_url"] = url
	}
	if m.UpgradeRanges != nil {
		c["flash_upgrade_ranges"] = m.UpgradeRanges
	}
	if m.Ranges != nil {
		c["flash_ranges"] = m.Ranges
	}
	if m.BlockBytes != nil {
		c["flash_block_bytes"] = *m.BlockBytes
	}
	if m.RangeBytes != nil {
		c["flash_range_bytes"] = *m.RangeBytes
	}
	if m.MaxRetries != nil {
		c["flash_max_retries"] = *m.MaxRetries
	}
	if m.PostFlashConfig != nil {
		c["post_flash_config"] = m.PostFlashConfig
		c["precheck_fields"] = m.PrecheckFields
	}
	return map[string]any{"type": "flash-firmware", "config": c}, nil
}
