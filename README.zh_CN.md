# CodeCraft Flash

[English](README.md) · [使用指南](docs/usage/README.zh_CN.md) · [真机性能测试](docs/benchmarks/README.zh_CN.md)

通过 Go CLI 或 Chrome 网页烧录 ESP 合并固件。两个入口使用同一份 Rust 内核，按清单核对镜像，在设备端 MD5 校验通过后复位。

Wio Terminal 和 Grove Beginner Kit 的应用烧录使用共享 Rust 内核，支持 Go CLI 和 Chrome Web Serial。

## 对比原版烧录工具

Wio Tracker L2 使用同一份 813,792 字节工厂 BIN、原生 USB、115200 波特率。每款工具全刷三轮，均完成设备 MD5 校验和复位。表中为各自入口的中位耗时。

| 入口 | 原版基线 | CodeCraft Flash rc.8 | 耗时减少 |
| --- | --- | --- | ---: |
| Go CLI | 乐鑫 Python esptool 5.7.0 · 6.91 秒 | 原生 Rust · 6.72 秒 | **2.7%** |
| Chrome | SenseCraft App 所用的 npm 原包 esptool-js 0.5.7 · 9.08 秒 | Rust WASM · 6.84 秒 | **24.7%** |

浏览器基线直接加载 npm 原包，其 bundle 与 SenseCraft App 安装的依赖逐字节一致，本次未加载应用的加速补丁。

Watcher 桌面时钟的合并 BIN 共 385,008 字节。3 Mbaud 三轮全刷中位数为原生 CLI **5.67 秒**、Chrome **5.56 秒**，六轮均通过设备 MD5。乐鑫官网烧录器和原版 CLI 在同一 Watcher 上均未完成这份镜像。[桌面时钟测试](docs/benchmarks/watcher-desktop-clock.json)

Watcher 指定镜像共 12,482,033 字节。3 Mbaud 三轮全刷的中位数为原生 CLI **78.89 秒**、Chrome **80.99 秒**，六轮均通过设备 MD5 校验。乐鑫官方网页的四档波特率和 Python 原版 CLI 均未取得全刷成功耗时，因此 Watcher 暂无相对提速百分比。 [运行记录及复现方法](docs/benchmarks/README.zh_CN.md)

## 支持的操作

- 全量写入合并工厂 BIN，或指定按扇区对齐的区间做局部更新。
- 对已烧录的区间做只读校验。需要核对每个字节时开启完整读回。
- 在 CLI 和浏览器订阅进度、结构化日志。重试事件携带受影响区间的地址和协议错误原因。
- 从本地 BIN 生成清单，或粘贴完整部署 JSON。实现 `serial-json-v1` 的固件可以在烧录后接收类型化配置，并验证重启后仍能读回。

## 安装 SDK

Go SDK 支持 macOS 和 Linux 的 arm64、amd64。原生烧录需要 cgo 和 C 编译器。Linux 还需要 libudev 开发文件。通过 npm 公共仓库安装 TypeScript 包。

```sh
go get github.com/Seeed-Solution/codecraft-flash/go@v0.3.10
npm install @seeed-studio/codecraft-flash
```

## 快速开始

在装有 Rust、Go 和 C 链接器的 macOS arm64 环境，从仓库根目录运行：

```sh
bash scripts/build-native.sh
./dist/codecraft-flash targets
./dist/codecraft-flash describe --target esp-idf/wio-tracker-l2 firmware.bin > manifest.json
./dist/codecraft-flash plan manifest.json
```

确认目标板及串口后，设置 `PORT` 并执行：

```sh
./dist/codecraft-flash flash --port "$PORT" --progress manifest.json firmware.bin
```

[使用指南](docs/usage/README.zh_CN.md)提供浏览器测试页面启动方式、**`@seeed-studio/codecraft-flash`** 安装、Go SDK 接入、日志、逐字节读回和应用配置示例。

## 设备覆盖范围

SDK 提供 13 个通用芯片目标和 9 个板型配置：8 个 ESP32-S3 板型，以及 ESP32-P4 的 reTerminal D1001。有板型时优先选板型；通用板选择准确的芯片目标（如 `esp/esp32c3`）和对应的未签名、未加密 NOR 合并固件。内核在写入前核对 ROM 身份、分区布局及实际 Flash 容量。USB 接线和稳定波特率需要按板型验证。

| 芯片目标 | Go 与 Web 适配 | 真机验收 |
| --- | --- | --- |
| ESP32-S3 | 已适配 | Sticky、Watcher、L2、E1001 已通过 Go 和 Chrome 全刷。[Sticky 快速升级与阅读进度验收](docs/benchmarks/sticky-esp-family-regression.json)。 |
| ESP32-P4 | 已适配 | reTerminal D1001 已用 Go CLI 完成全刷、逐字节读回和烧录后写参，通用目标 `esp/esp32p4` 与专属目标 `esp-idf/reterminal-d1001` 都通过。实测 Flash 为 32 MiB。Chrome 真机验收待补。 |
| ESP32、ESP32-C2/C3/C5/C6/C61 | 已适配 | 待这些芯片的真机验证 |
| ESP32-H2/H21/H4、ESP32-S2/S31 | 已适配 | 待这些芯片的真机验证 |

13 个通用目标均已用 WASM 内核通过模拟 ROM 写入、设备 MD5 和逐字节读回。P4 按芯片修订版选择 stub。固定版本的 C2 stub 支持 ECO0 之后的修订版，C2 ECO0 需使用 ROM 烧录工具。详见[目标清单](go/targets.json)和[真机实测](docs/benchmarks/README.zh_CN.md)。Watcher 使用底部 USB-C 的 ESP 接口。SenseCAP Indicator 需要选择 `dx` 或 `gx` 变体。应用配置需要固件实现相应协议。


[清单格式](contracts/manifest-v1.schema.json) · [部署示例](examples/typed-form-deployment.json) · [Rust CLI](rust/README.zh_CN.md) · [乐鑫 RAM stub 来源](go/assets/PROVENANCE.md)

## 许可证

CodeCraft Flash 使用 [Apache-2.0](LICENSE) 许可证。第三方组件遵循各自许可证。参见 [Espressif RAM stub 来源说明](go/assets/PROVENANCE.md)。
