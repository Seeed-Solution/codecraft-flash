# Using CodeCraft Flash

[简体中文](README.zh_CN.md) · [Project overview](../../README.md)

## Arduino application flashing

Choose the declared board and its compiled sketch. The SDK writes each affected flash block and compares every byte read back before requesting a restart. The receipt reports the file size, application bytes, physical block bytes and connection, write and verify times.

| Target | File | USB bootloader | Flash range |
| --- | --- | --- | --- |
| `arduino/wio-terminal` | `.ino.bin` | SAM-BA over native USB, board VID/PID and SAMD51P19A identity checked | From `0x4000` through `0x7ffff`, 8 KiB erase blocks |
| `arduino/grove-beginner-kit` | `.ino.hex` | Uno Optiboot at 115200, ATmega328P signature checked | Below `0x7e00`, 128-byte pages |

Select the post-October-2025 Grove kit explicitly. A USB bridge and AVR signature can also occur on other Uno boards. Choose the ordinary sketch HEX. The SDK rejects bootloader addresses. Gaps and bytes beyond the sketch within a touched block are read before erase and restored during a successful write. Leave power connected until verification finishes.

```sh
codecraft-flash arduino inspect --target arduino/wio-terminal display_buttons.ino.bin
codecraft-flash arduino flash --target arduino/wio-terminal --port PORT --progress --log display_buttons.ino.bin
codecraft-flash arduino flash --target arduino/grove-beginner-kit --port PORT led_blink.ino.hex
```

Go exposes `InspectArduino` and `FlashArduino`. The static browser demo at `/arduino.html` uses `inspectArduino`, `requestArduinoPort` and `flashArduino` with Chrome Web Serial and the shared Rust/WASM worker. In a browser app, call the port picker from a user gesture. For a running Wio, pass `onBootloaderPort` to let the user select the re-enumerated bootloader via a second click. Alternatively enter its bootloader with two quick reset-switch movements and select the bootloader port directly. Go tries the same port path or USB serial number after its 1200-bps touch. Use the confirmed bootloader port if automatic identification times out.

Web `portSelectionMs` records time spent reselecting a port. `elapsedMs` excludes that prompt and the initial browser chooser. Wio firmware for its RTL8720DN radio and external QSPI storage are separate. Grove is simulator-tested on native and Chrome. [Seeed SAMD board definitions](https://github.com/Seeed-Studio/ArduinoCore-samd/blob/master/boards.txt) · [Wio stock bootloader](https://github.com/Seeed-Studio/uf2-samdx1/blob/d73dd64/src/sam_ba_monitor.c) · [Arduino AVR Uno profile](https://github.com/arduino/ArduinoCore-avr/blob/1.8.8/boards.txt)

Wio Terminal, stock bootloader `d73dd64`, macOS on Apple Silicon. One full `display_buttons` run per client on the same board, 59,480 image bytes, 65,536 bytes programmed and compared.

| Client | Write | Verify | Total |
| --- | ---: | ---: | ---: |
| Go native, starting in bootloader | 674 ms | 160 ms | 850 ms |
| Desktop Chrome WASM, starting in application | 699 ms | 166 ms | 1,168 ms |
| Seeeduino BOSSA 1.8, starting in bootloader | 794 ms | 207 ms | 2,570 ms |

BOSSA reported verification of 59,480 bytes. Its total is process wall time. The SDK totals are operation times. Chrome excludes human port selection. The first upload through Arduino CLI failed at the first block. The reported BOSSA time comes from a successful retry using the stock board-package flags. After the SDK flash, the screen title and A button were physically confirmed.

## Install a reCamera Pro application

Open **reCamera Pro 应用安装** in the Chrome demo and connect a camera with USB ADB enabled. Choose the application `.tar.gz` and matching `.tar.gz.sig`, then select the device. Close any native ADB client holding the USB interface. The device must already trust the publisher's public key. For a test device, register the Owner public key once through the device's trust-management API or an authorized provisioning workflow.

The Web SDK's `installReCameraApp(packageFile, signatureFile, { onProgress })` sends the signed package over WebUSB and invokes the firmware's AppMgr install command. It returns the app ID and version after AppMgr verifies and installs the package. An upgrade may restart a running app. Serve the page over HTTPS or localhost.

## Build the CLI and browser page

Run these commands from a fresh checkout. The tested native host is macOS arm64 with Go 1.24, Rust 1.89 and a C linker. The Web SDK uses Node 24 with npm. The browser must support Web Serial and WebAssembly JSPI. Chrome 158 on macOS was used for physical acceptance.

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

Open [the local flash page](http://127.0.0.1:18765/). For a hosted page, serve `dist/site` over HTTPS. The worker and `core.wasm` must remain beside the bundled JavaScript.

## Flash a complete image

Choose the factory BIN built for the actual board. Set `PORT` to its confirmed serial port. On Watcher, use the bottom USB-C and select the ESP32-S3 interface. The Himax interface uses the same bridge vendor and product IDs.

```sh
export PORT=/dev/cu.YOUR_CONFIRMED_PORT
./dist/codecraft-flash describe --target esp-idf/wio-tracker-l2 firmware.bin > manifest.json
./dist/codecraft-flash plan manifest.json
./dist/codecraft-flash flash --port "$PORT" --progress manifest.json firmware.bin
```

The manifest binds the board, variant where required, file size, SHA-256, address and baud. Full mode programs the entire input, including padding, from address zero. Erase covers the touched sectors. Data in those sectors can be overwritten. The input must be a merged factory image containing the partition table and application.

### App-region and Muse segment contract (E100x `0x90000`)

- `address` is the absolute chip flash start (for example E1001/E1002 app region `0x90000`).
- `ranges[].offset` / `length` are **offsets inside the BIN file**, not flash addresses. A whole app/segment package is `{ offset: 0, length: sizeBytes }`. Do **not** put `0x90000` into `ranges.offset`.
- Factory-layout checks run only when `address === 0` and `writePolicy === "full-image"`. Non-zero addresses, or Muse `flashSegments` using `selected-ranges`, validate alignment, size and SHA-256 only.
- Hosts may keep using esptool for small app packages; to program `0x90000` via CodeCraft, follow the `address` / `ranges` split above.

In Chrome, paste a complete deployment JSON or SDK manifest, select the matching BIN and click the flash button. With only a factory BIN, select the target and generate a manifest on the page. Under advanced options, change baud, block size, retry limit or select explicit Flash ranges. Range offsets refer to positions in the original BIN. Start each range on a 4 KiB boundary. An end before the end of the file must be aligned too. See the [manifest schema](../../contracts/manifest-v1.schema.json).

The programming menu offers 115200, 230400, 460800 and 921600 baud for every supported ESP target. Watcher also offers 2000000 and 3000000 on its bottom ESP port. Loading a manifest selects its programming rate. With a local BIN, selecting the board shows its default rate and the available alternatives. [Espressif programming menu](https://espressif.github.io/esptool-js/)

## Verify, log and configure

```sh
./dist/codecraft-flash flash --port "$PORT" --readback --log manifest.json firmware.bin 2>flash.jsonl
./dist/codecraft-flash verify --port "$PORT" --readback manifest.json firmware.bin
./dist/codecraft-flash config --port "$PORT" --verify-reboot manifest.json values.json
```

The first command rewrites the image and compares every selected byte before boot. The second performs a read-only check. If the application updates NVS on boot, use immutable ranges when verifying later. The third requires application support for `serial-json-v1` and matching declarations in the manifest. The browser renders `precheck_fields` and accepts a local values JSON file. Keep credentials outside the manifest. A firmware flash can succeed even if the subsequent configuration handshake fails.

`onProgress` / `OnProgress` report stage bytes, totals, retries and an overall percentage. Successful reset brings firmware progress to 100%. `onLog` / `OnLog` emit ordered events with timestamp, operation, severity, stage, code and message. Flash interval retries include their address and cause. The page supports copying or exporting the log. The CLI sends diagnostic JSON Lines to stderr and the final receipt to stdout. Use `--log` alone when parsing stderr as JSON Lines.

The percentage estimates overall work using six units per byte for writing or optional readback and one unit per byte for MD5 verification. Within a write interval, an acknowledged compressed frame can advance the estimate by a whole percentage point. The byte counters advance when the interval finishes. Retries keep the highest percentage reached. A full image produces a single device MD5 result, and a successful reset completes the final percentage point.

## Integrate TypeScript

Install the TypeScript package from the public npm registry. Call the port picker from a user click. Serve `core-worker.js` and `core.wasm` together and pass `workerURL` if the worker is served from a custom URL.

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

## Integrate Go

Install v0.3.10 from the `Seeed-Solution` module. It includes native archives for macOS and Linux on arm64 and amd64. Enable cgo and install a C compiler. On Debian or Ubuntu, install `libudev-dev`.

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

The Go hardware path requires cgo. [Supported profiles](../../go/targets.json) · [Example deployment with typed settings](../../examples/typed-form-deployment.json) · [Reproduce performance measurements](../benchmarks/README.md)

### Quick upgrade

Keep `writePolicy: "full-image"` for installation. Publishers may additionally declare `upgradeRanges`, an ordered list of sector-aligned `{offset,length}` pairs covering complete application or immutable asset partitions. In Hub blocks the field is `flash_upgrade_ranges`. Leave NVS, user files and any runtime-managed storage outside this list. The BIN's SHA-256 binds the contents of every range.

Select **Advanced → Quick upgrade** in the demo, or set `writePolicy` to `quick-upgrade` for Go FlashNative or Web flash. The Rust core checks the installed partition table against the image before writing, compares each declared partition by device MD5, writes changed partitions and verifies them before reset. The receipt reports `programmedBytes`, `skippedBytes` (matching partitions), `preservedBytes` (outside the list within the image), `skippedRanges` and `compareMs`. Changing the partition layout requires a separately selected installation. Quick upgrade performs in-place partition writes.

### Generic ESP boards

Choose a board profile or one of the 13 generic chip targets. For example, describe a merged C3 image using `codecraft-flash describe --target esp/esp32c3 firmware.bin`. Use its returned target, format, size and SHA-256 in the deployment. For classic ESP32 use `esp/esp32`. Generic profiles accept merged images up to 32 MiB at base address zero. The bootloader inside the file starts at the chip-specific offset; the core checks physical JEDEC capacity before writing. Generic targets use the Rust-backed Go FlashNative and Web flash entry points. Board-specific wiring and on-device support are listed in the [support matrix](../../README.md).

## Handling operation failures

Go's Rust-backed flash, verify, probe and configure calls return a `*flash.FlashError`. Browser `flash`, `verify` and `configure` reject with the exported `FlashError`. Branch on `code` and `stage`. The optional `address` is a byte offset, including zero. If reset also fails after an unsuccessful comparison, `cleanup` describes the secondary failure.

| Code | What the caller can do |
| --- | --- |
| `chip.mismatch` | Select the target matching the connected chip. |
| `chip.not_detected` | The ESP ROM never answered the first connection: the device is not in download mode, is not an ESP chip, or the board cannot auto-reset into ROM. Report that no usable device was detected; do not fall back to esptool. A failed reconnect during a write still reports `transport.timeout`. |
| `transport.busy` | The serial port is already in use (opened by this page or held by another program). Ask the user to close the other connection and retry. Web classifies `InvalidStateError` and `NetworkError` from `port.open()`. |
| `transport.bridge_mismatch` | The port's USB serial bridge does not match the target profile, so the plugin refuses before opening the port. Profiles bind a USB VID/PID only where it is known: `esp-idf/reterminal-e1001` (`1a86:7523`, CH340) and `esp-idf/reterminal-sticky` (`1a86:55d3`), which share chip and flash size and would otherwise be indistinguishable. Report that no usable device was detected; do not fall back to esptool. Limit: the ids identify the bridge chip, not the board, so boards using the same CH340 (E1002, Indicator) still cannot be told apart from E1001. |
| `transport.open_failed` | The port could not be opened for another reason, such as permissions or a missing device. |
| `image.size_mismatch` | Check BIN length against manifest `sizeBytes`. |
| `image.sha256_mismatch` | Check BIN against manifest SHA-256. |
| `image.factory_layout_mismatch` | Merged factory image missing boot/partition/app; Muse multi-segment should not hit this (`selected-ranges`). May fall back to esptool. |
| `image.invalid` | Other image problems (missing file, read failure, …). |
| `transport.io`, `transport.timeout` | Check the serial connection and use the reported stage and offset to diagnose the transfer. |
| `verify.md5_mismatch` | Treat the indicated flash range as unverified. |
| `config.persistence_failed`, `config.readback_mismatch` | Report configuration failure separately from completed firmware programming. |
| `operation.cancelled` | Handle cancellation. Go retains `errors.Is(err, context.Canceled)`; Web exposes the signal reason through `cause`. |

```go
var failure *flash.FlashError
if errors.As(err, &failure) && failure.Code == "verify.md5_mismatch" {
    log.Printf("Verification failed during %s: %s", failure.Stage, failure.Message)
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

Terminal diagnostics keep `operation.failed` or `operation.cancelled` in `code` and expose the specific `failureCode`. Offline planning uses the same error type. Invalid manifests return `manifest.invalid` in the `prepare` stage. Firmware prepare failures use `image.size_mismatch`, `image.sha256_mismatch`, `image.factory_layout_mismatch`, or generic `image.invalid`. The native and WASM ABI return exactly one member, `result` on success or `failure` on error.
