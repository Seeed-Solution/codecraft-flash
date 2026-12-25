# CodeCraft Flash 使用指南

[English](README.md) · [项目概览](../../README.zh_CN.md)

## Arduino 应用烧录

选择板型和对应的编译产物。SDK 写入应用覆盖的 Flash 块，逐字节读回通过后请求复位。结果包含文件大小、应用字节数、实际写入块字节数，以及连接、写入、校验耗时。

| 目标 | 固件 | USB 下载接口 | 应用区域 |
| --- | --- | --- | --- |
| `arduino/wio-terminal` | `.ino.bin` | 原生 USB SAM-BA，核对板级 VID/PID 和 SAMD51P19A 芯片身份 | `0x4000` 至 `0x7ffff`，8 KiB 擦除块 |
| `arduino/grove-beginner-kit` | `.ino.hex` | Uno Optiboot，115200 baud，核对 ATmega328P 签名 | `0x7e00` 以下，128 字节页 |

请确认连接的是 2025 年 10 月后的 Grove 套件。其他 Uno 板也可能使用相同的串口桥和 MCU。选择普通 sketch HEX，SDK 会拒绝指向 bootloader 的地址。对于 HEX 空洞和末块中的其他字节，SDK 在擦除前读取，在本次成功写入时恢复。保持供电至校验完成。

```sh
codecraft-flash arduino inspect --target arduino/wio-terminal display_buttons.ino.bin
codecraft-flash arduino flash --target arduino/wio-terminal --port PORT --progress --log display_buttons.ino.bin
codecraft-flash arduino flash --target arduino/grove-beginner-kit --port PORT led_blink.ino.hex
```

Go 提供 `InspectArduino` 和 `FlashArduino`。静态测试页 `/arduino.html` 使用 `inspectArduino`、`requestArduinoPort`、`flashArduino`，通过 Chrome Web Serial 调用同一 Rust 内核的 WASM 版本。浏览器端在用户点击时打开串口选择框。若连接的是运行中的 Wio，通过 `onBootloaderPort` 在第二次点击时选择重新枚举的串口。也可快速拨动复位开关两次，直接选择 bootloader 串口。Go 用 1200 bps 触发切换后，通过原串口路径或 USB 序列号重新识别。识别超时后，可指定已确认的 bootloader 串口。

Web 的 `portSelectionMs` 单列重选串口耗时，`elapsedMs` 排除该等待和首次授权弹窗。Wio 的 RTL8720DN 无线固件与外部 QSPI 存储独立。Grove 已通过原生与 Chrome 模拟设备测试，真机待验。[Seeed 板级定义](https://github.com/Seeed-Studio/ArduinoCore-samd/blob/master/boards.txt) · [Wio 官方 bootloader](https://github.com/Seeed-Studio/uf2-samdx1/blob/d73dd64/src/sam_ba_monitor.c) · [Arduino Uno 配置](https://github.com/arduino/ArduinoCore-avr/blob/1.8.8/boards.txt)

Wio Terminal 真机搭载原厂 bootloader `d73dd64`，连接 Apple Silicon Mac。两端使用同一份 `display_buttons` 应用，各全刷一次。镜像 59,480 字节，实际写入并逐字节校验 65,536 字节。

| 入口 | 写入 | 校验 | 总耗时 |
| --- | ---: | ---: | ---: |
| Go 原生，起始为下载模式 | 674 ms | 160 ms | 850 ms |
| 桌面 Chrome WASM，起始为应用模式 | 699 ms | 166 ms | 1,168 ms |
| Seeeduino BOSSA 1.8，起始为下载模式 | 794 ms | 207 ms | 2,570 ms |

BOSSA 报告校验 59,480 字节，总耗时取进程运行时间。SDK 总耗时取烧录操作时间，Chrome 单列用户选择串口的等待。首次通过 Arduino CLI 上传在首块失败，表中 BOSSA 数据来自使用原厂板包参数的一次成功重测。SDK 烧录后已在真机确认屏幕标题和 A 键响应。

## reCamera Pro 应用安装

在 Chrome 打开演示页的「reCamera Pro 应用安装」，用 USB-C 数据线连接已启用 USB ADB 的相机。选择应用 `.tar.gz` 和同名的 `.tar.gz.sig` 后点击「选择设备并安装」。如果本机 ADB 占用了接口，先停止占用该接口的客户端。设备需要提前信任发布方的公钥。测试设备可通过设备的信任管理 API 或经授权的设备配置流程一次性登记 Owner 公钥。

Web SDK 的 `installReCameraApp(packageFile, signatureFile, { onProgress })` 通过 WebUSB 传输签名包，再调用固件的 AppMgr 安装命令。AppMgr 完成验签和安装后，SDK 才返回应用 ID 和版本。升级运行中的应用可能会重启应用。页面需要通过 HTTPS 或本机地址访问。

## 构建 CLI 和浏览器页面

从新检出的仓库根目录运行以下命令。原生端已在 macOS arm64、Go 1.24、Rust 1.89 和 C 链接器环境中验证。Web 构建使用 Node 24 和 npm。浏览器需要支持 Web Serial 和 WebAssembly JSPI，真机验收使用 macOS 上的 Chrome 158。

```sh
git clone https://github.com/Seeed-Solution/codecraft-flash.git
cd codecraft-flash
bash scripts/build-native.sh
./dist/codecraft-flash targets

rustup target add wasm32-wasip1
(cd web && npm ci && npm run build && mkdir -p ../dist && npm pack --pack-destination ../dist)
node scripts/build-demo.mjs
node scripts/serve-demo.mjs
```

打开[本地烧录页](http://127.0.0.1:18765/)。部署到其他主机时，通过 HTTPS 提供 `dist/site`，将 Worker 和 `core.wasm` 放在页面打包脚本旁。

## 全量烧录

选择为实际板型构建的工厂 BIN，将 `PORT` 设为已确认的串口。Watcher 使用底部 USB-C，选择 ESP32-S3 接口。Himax 接口的 USB 厂商和产品 ID 与其相同。

```sh
export PORT=/dev/cu.YOUR_CONFIRMED_PORT
./dist/codecraft-flash describe --target esp-idf/wio-tracker-l2 firmware.bin > manifest.json
./dist/codecraft-flash plan manifest.json
./dist/codecraft-flash flash --port "$PORT" --progress manifest.json firmware.bin
```

清单绑定板型、适用的变体、大小、SHA-256、起始地址和波特率。全量模式从地址零写入整个文件，包含填充字节。擦除覆盖所有触及的扇区，原有数据可能被覆盖。输入须为包含分区表与应用的合并工厂镜像。

### 应用区与 Muse 多段契约（E100x `0x90000` 等）

- `address`：芯片绝对写起始（如 E1001/E1002 应用区 `0x90000`）。
- `ranges[].offset` / `length`：**BIN 文件内**偏移与长度，不是 Flash 地址。整段应用包应为 `{ offset: 0, length: sizeBytes }`；**不要**把 `0x90000` 填进 `ranges.offset`。
- 厂测合并布局校验仅在 `address === 0` 且 `writePolicy === "full-image"` 时执行。非 0 地址，或 Muse `flashSegments` 使用的 `selected-ranges`，只校验对齐、体积与 SHA-256。
- 主机若只需写应用小包，可继续走 esptool；要用 CodeCraft 写 `0x90000`，须遵守上述 `address` / `ranges` 分工。

在 Chrome 中粘贴完整部署 JSON 或 SDK 清单，选取对应 BIN，点击「全量烧录」。只有 BIN 时，可以在页面选择板型并生成清单。高级模式支持修改波特率、块大小、重试次数，或选择局部 Flash 区间。区间偏移与原始 BIN 中的偏移相同。起点须按 4 KiB 对齐，终点如果不是文件末尾也须对齐。[清单格式](../../contracts/manifest-v1.schema.json)

所有已支持的 ESP 板型均可选择 115200、230400、460800 和 921600 baud。Watcher 底部 ESP 接口另有 2000000 和 3000000 两档。粘贴清单后选中清单指定的速率。使用本地 BIN 时，选板即可查看默认速率和其他可选档位。[乐鑫官方烧录页面](https://espressif.github.io/esptool-js/)

## 校验、日志与配置

```sh
./dist/codecraft-flash flash --port "$PORT" --readback --log manifest.json firmware.bin 2>flash.jsonl
./dist/codecraft-flash verify --port "$PORT" --readback manifest.json firmware.bin
./dist/codecraft-flash config --port "$PORT" --verify-reboot manifest.json values.json
```

第一条命令烧录并在启动前逐字节读回比对。第二条只读校验。应用启动后可能更新 NVS，后续校验可选择不可变区间。第三条要求固件支持 `serial-json-v1`，并在清单声明匹配的应用配置协议。页面按 `precheck_fields` 渲染表单，可导入本地参数值 JSON。凭据单独保存在参数文件中。固件烧录成功后，应用配置握手仍可能失败。

`onProgress` / `OnProgress` 提供阶段字节数、总量、重试次数和总百分比；成功复位后固件进度到 100%。`onLog` / `OnLog` 按顺序提供时间戳、操作、级别、阶段、事件码和说明，区间重试附带地址和原因。页面支持复制、导出日志。CLI 将 JSON Lines 日志写到 stderr，最终回执写到 stdout。需要逐行解析 stderr 时单独使用 `--log`。

总百分比按阶段估算工作量。写入和可选读回每字节各计 6 个单位，设备 MD5 校验每字节计 1 个单位。区间内按已应答的压缩帧更新估算值，跨过整百分点时上报。字节计数在区间确认完成时更新。重试期间百分比保持单调。全量镜像只返回一次设备 MD5 结果，成功复位后到达 100%。

## 接入 TypeScript

通过 npm 公共仓库安装 TypeScript 包。在用户点击事件中调用串口选择器，将 `core-worker.js` 和 `core.wasm` 放在同一目录，可用 `workerURL` 指定 Worker 地址。

```sh
npm install @seeed-studio/codecraft-flash
```

```ts
import { flash, parseDeployment, requestPort } from '@seeed-studio/codecraft-flash';

async function program(deployment: unknown, file: File) {
  const manifest = parseDeployment(deployment);
  const port = await requestPort(manifest.target);
  const bytes = new Uint8Array(await file.arrayBuffer());
  return flash(port, manifest, bytes, {
    readback: true,
    onProgress: e => console.log(e.stage, e.percent),
    onLog: e => console.log(e.code, e.message),
  });
}
```

## 接入 Go

安装 `Seeed-Solution` 下的 Go 模块 v0.3.10。macOS 和 Linux 的 arm64、amd64 原生静态库已随模块提供。启用 cgo 并安装 C 编译器。Debian/Ubuntu 还需要 `libudev-dev`。

```sh
go get github.com/Seeed-Solution/codecraft-flash/go@v0.3.10
go install github.com/Seeed-Solution/codecraft-flash/go/cmd/codecraft-flash@v0.3.10
```

```go
import (
    "context"
    "io"
    "log"

    flash "github.com/Seeed-Solution/codecraft-flash/go"
)

func program(ctx context.Context, port string, deployment []byte, image io.Reader) (flash.NativeResult, error) {
    manifest, err := flash.ReadDeployment(deployment)
    if err != nil {
        return flash.NativeResult{}, err
    }
    return flash.FlashNative(ctx, manifest, image, flash.NativeOptions{
        Port: port, Readback: true,
        OnProgress: func(e flash.Progress) { log.Printf("%s %d%%", e.Stage, e.Percent) },
        OnLog: func(e flash.LogEvent) { log.Printf("%s %s", e.Code, e.Message) },
    })
}
```

Go 的硬件操作需要启用 cgo。[支持的设备配置](../../go/targets.json) · [带类型参数的部署示例](../../examples/typed-form-deployment.json) · [复现性能测试](../benchmarks/README.zh_CN.md)

### 快速升级

安装时使用默认的 `writePolicy: "full-image"`。发布者可以另行声明 `upgradeRanges`，按地址顺序列出完整程序分区或只读资源分区的 `{offset,length}`，起点和长度均按扇区对齐。Hub 部署块使用字段 `flash_upgrade_ranges`。NVS、用户文件和运行时管理的存储留在清单之外。整份 BIN 的 SHA-256 绑定每段内容。

在测试页选择 **高级模式 → 快速升级**，或在 Go FlashNative、Web flash 中设置 `writePolicy` 为 `quick-upgrade`。Rust 内核先核对设备与镜像的分区表，再用设备 MD5 比对声明的各段，写入有变化的分区，并在复位前校验。回执提供实际写入量 `programmedBytes`、相同跳过量 `skippedBytes`、镜像内清单以外的保留量 `preservedBytes`、跳过区间 `skippedRanges` 和比对耗时 `compareMs`。变更分区布局需另选安装模式。快速升级会原地写入分区。

### 通用 ESP 开发板

可以选择具体板型或 13 个通用芯片目标。例如用 `codecraft-flash describe --target esp/esp32c3 firmware.bin` 生成 C3 合并固件的目标、格式、大小和 SHA-256。经典 ESP32 的目标为 `esp/esp32`。通用目标接受基址为零、最大 32 MiB 的合并文件。文件内的 bootloader 偏移由芯片决定，实际可写容量在烧录前通过 JEDEC 检查。Go 使用 Rust 内核的 FlashNative，Web 使用 flash。板型接线与真机覆盖见[支持清单](../../README.zh_CN.md)。

## 处理烧录错误

Go 的 Rust 烧录、校验、识别和配置接口返回 `*flash.FlashError`。Web 的 `flash`、`verify` 和 `configure` 抛出 SDK 导出的 `FlashError`。调用方按 `code` 和 `stage` 处理。可选的 `address` 是字节偏移，零也是有效地址。校验失败后如果复位也失败，`cleanup` 单独记录复位错误。

| 错误码 | 调用方处理 |
| --- | --- |
| `chip.mismatch` | 提示选择与当前芯片匹配的目标。 |
| `chip.not_detected` | 首次连接时 ROM 一直没有应答：设备未进入下载模式、不是 ESP 芯片，或板子不支持自动复位。提示「未识别到可用设备」，不要回退 esptool。写入中途重连失败仍报 `transport.timeout`。 |
| `transport.busy` | 串口已被占用（同页已打开，或其他程序占着）。提示关闭其他串口连接后重试。Web 端按 `port.open()` 抛出的 `InvalidStateError` / `NetworkError` 归类。 |
| `transport.bridge_mismatch` | 串口的 USB 转串口芯片与目标板型不符，插件在打开串口前就拒绝。目前只有已知编号的板型做了绑定：`esp-idf/reterminal-e1001`（`1a86:7523`，CH340）、`esp-idf/reterminal-sticky`（`1a86:55d3`）——两者芯片和 Flash 容量相同，否则无法区分。提示「未识别到可用设备」，不要回退 esptool。局限：USB 编号只代表串口芯片、不代表板子，同样用 CH340 的 E1002、Indicator 仍无法与 E1001 区分。 |
| `transport.open_failed` | 其它打不开串口的情况（权限、设备不存在等）。 |
| `image.size_mismatch` | 核对 BIN 体积与清单 `sizeBytes`。 |
| `image.sha256_mismatch` | 核对 BIN 与清单 SHA-256。 |
| `image.factory_layout_mismatch` | 厂测合并包缺 boot/分区表/app；Muse 多段不应出现此码（应走 `selected-ranges`）。可回退 esptool。 |
| `image.invalid` | 其它镜像问题（缺文件、读失败等）。 |
| `transport.io`、`transport.timeout` | 检查串口连接，结合阶段和偏移定位中断点。 |
| `verify.md5_mismatch` | 将对应 Flash 区间标记为校验失败。 |
| `config.persistence_failed`、`config.readback_mismatch` | 单独展示配置失败，保留已完成的固件烧录结果。 |
| `operation.cancelled` | Go 可继续使用 `errors.Is(err, context.Canceled)`。Web 可从 `cause` 取得取消原因。 |

```go
var failure *flash.FlashError
if errors.As(err, &failure) && failure.Code == "verify.md5_mismatch" {
    log.Printf("校验失败，阶段 %s，原因 %s", failure.Stage, failure.Message)
}
```

```ts
import { flash, FlashError } from '@seeed-studio/codecraft-flash';

try {
  await flash(port, manifest, bytes);
} catch (error) {
  if (error instanceof FlashError && error.code === 'chip.mismatch') {
    showTargetPicker();
  } else {
    throw error;
  }
}
```

终止日志的 `code` 为 `operation.failed` 或 `operation.cancelled`，`failureCode` 给出具体原因。离线计划使用同一错误类型。无效清单返回 `manifest.invalid`。固件 prepare 失败使用 `image.size_mismatch` / `image.sha256_mismatch` / `image.factory_layout_mismatch`，或泛化的 `image.invalid`，阶段均为 `prepare`。原生和 WASM 的 ABI 成功时返回 `result`，失败时返回结构化 `failure`。
