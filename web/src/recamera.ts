import {Adb, AdbDaemonTransport} from '@yume-chan/adb';
import AdbWebCredentialStore from '@yume-chan/adb-credential-web';
import {AdbDaemonWebUsbDevice, AdbDaemonWebUsbDeviceManager} from '@yume-chan/adb-daemon-webusb';
import {ReadableStream} from '@yume-chan/stream-extra';
import {FlashError, hostFailure} from './errors.js';

export interface ReCameraProgress {
  stage: 'connect' | 'upload' | 'install';
  uploadedBytes: number;
  totalBytes: number;
}

export interface ReCameraInstallResult {
  appId: string;
  version: string;
  restarted: boolean;
  cleanupWarning?: FlashError;
}

const filters = [{vendorId: 0x2886, productId: 0x9002}];
const stageRoot = '/userdata/appstage';
const stagePath = /^\/userdata\/appstage\/codecraft-[A-Za-z0-9]{10}$/;
const maxPackageBytes = 10 * 1024 ** 3;
const maxSignatureBytes = 16 * 1024;
const appmgrPython = 'PYTHONPATH=/usr/lib/recamera:/usr/lib/python3.11/site-packages ' +
  'LD_LIBRARY_PATH=/usr/lib:/oem/usr/lib:/oem/lib /usr/bin/python3 -B';

async function shell(adb: Adb, command: string) {
  // This firmware's legacy adbd supports shell: and has no exec: exit status.
  const frame = 'CODECRAFT_' + crypto.randomUUID().replaceAll('-', '');
  const socket = await adb.createSocket(
    'shell:printf \'\\n%s\\n\' ' + frame +
    '; ( ' + command + ' ); printf \'\\n%s:%s\\n\' ' + frame + ' "$?"'
  );
  const reader = socket.readable.getReader();
  const decoder = new TextDecoder();
  let output = '';
  try {
    for (;;) {
      const next = await reader.read();
      if (next.done) break;
      output += decoder.decode(next.value, {stream: true});
      if (output.length > 32 * 1024) throw new Error('ADB response exceeded its limit');
    }
    output += decoder.decode();
  } finally {
    reader.releaseLock();
    await socket.close();
  }
  const framed = output.replaceAll('\r\n', '\n');
  const start = framed.indexOf('\n' + frame + '\n');
  const end = framed.lastIndexOf('\n' + frame + ':');
  const status = framed.slice(end + frame.length + 2).trim();
  if (start < 0 || end <= start || !/^\d+$/.test(status)) throw new Error('Incomplete ADB response');
  return {status: Number(status), body: framed.slice(start + frame.length + 2, end).trim()};
}

async function signatureRejected(adb: Adb, packagePath: string): Promise<boolean> {
  // The install CLI shares one exit code for all rejections. Inspect the signed
  // package only on failure and classify the underlying typed verifier error.
  const inspect = [
    'import sys',
    'from appmgr import installer, signing',
    'try:',
    '    installer.inspect(sys.argv[1])',
    'except installer.InstallError as error:',
    '    sys.exit(42 if isinstance(error.__cause__, signing.SignatureError) else 1)',
  ].join('\n');
  const response = await shell(adb, `${appmgrPython} -c '${inspect}' '${packagePath}' 2>/dev/null`);
  return response.status === 42;
}

/**
 * Install a signed App Center bundle over the reCamera Pro USB debug interface.
 * Call from a user gesture so Chrome can request access to the camera.
 */
export async function installReCameraApp(
  app: File,
  signature: File,
  options: {onProgress?: (progress: ReCameraProgress) => void} = {}
): Promise<ReCameraInstallResult> {
  if (!/^[A-Za-z0-9][A-Za-z0-9._-]{0,127}\.tar\.gz$/.test(app.name) ||
      app.size === 0 || app.size > maxPackageBytes) {
    throw hostFailure('recamera.invalid_package', 'prepare', 'Select a valid reCamera Pro .tar.gz application package.');
  }
  if (signature.name !== app.name + '.sig' || signature.size === 0 || signature.size > maxSignatureBytes) {
    throw hostFailure('recamera.invalid_signature', 'prepare', 'Select the matching .tar.gz.sig signature.');
  }
  const manager = typeof navigator !== 'undefined' ? AdbDaemonWebUsbDeviceManager.BROWSER : undefined;
  if (!manager) {
    throw hostFailure('recamera.webusb_unavailable', 'connect', 'WebUSB is unavailable. Open this page in Chrome over HTTPS or localhost.');
  }

  let device: AdbDaemonWebUsbDevice | undefined;
  let transport: AdbDaemonTransport | undefined;
  let adb: Adb | undefined;
  let directory: string | undefined;
  let stage: 'connect' | 'stage' | 'upload' | 'install' = 'connect';
  let installPending = false;
  let uploadedBytes = 0;
  let result: ReCameraInstallResult | undefined;
  let failure: FlashError | undefined;
  let cleanupWarning: FlashError | undefined;
  const totalBytes = app.size + signature.size;
  const progress = (next: ReCameraProgress['stage']) => options.onProgress?.({stage: next, uploadedBytes, totalBytes});

  try {
    const requested = manager.requestDevice({filters});
    progress('connect');
    device = await requested;
    if (!device) throw hostFailure('recamera.selection_cancelled', 'connect', 'No reCamera Pro was selected.');
    const signatureText = (await signature.text()).trim();
    if (!signatureText || !/^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?$/.test(signatureText)) {
      throw hostFailure('recamera.invalid_signature', 'prepare', 'The signature file must contain a Base64 ECDSA signature.');
    }
    transport = await AdbDaemonTransport.authenticate({
      serial: device.serial,
      connection: await device.connect(),
      credentialStore: new AdbWebCredentialStore('CodeCraft Flash'),
    });
    adb = new Adb(transport);

    stage = 'stage';
    const staging = await shell(adb, `umask 077; mktemp -d ${stageRoot}/codecraft-XXXXXXXXXX`);
    if (staging.status !== 0 || !stagePath.test(staging.body)) {
      throw hostFailure('recamera.staging_failed', stage, 'Could not create an AppMgr staging directory on the camera.');
    }
    directory = staging.body;
    const packagePath = directory + '/app.tar.gz';

    stage = 'upload';
    progress('upload');
    const sync = await adb.sync();
    try {
      for (const [file, filename] of [[app, packagePath], [signature, packagePath + '.sig']] as const) {
        const reader = file.stream().getReader();
        const stream = new ReadableStream<Uint8Array>({
          async pull(controller) {
            const chunk = await reader.read();
            if (chunk.done) {
              controller.close();
              return;
            }
            controller.enqueue(chunk.value);
            uploadedBytes += chunk.value.byteLength;
            progress('upload');
          },
          cancel: reason => reader.cancel(reason),
        });
        await sync.write({filename, file: stream, permission: 0o600});
      }
    } finally {
      await sync.dispose().catch(() => {});
    }

    stage = 'install';
    progress('install');
    installPending = true;
    const installed = await shell(adb, `${appmgrPython} -m appmgr install '${packagePath}' 2>/dev/null`);
    installPending = false;
    if (installed.status !== 0) {
      if (await signatureRejected(adb, packagePath).catch(() => false)) {
        throw hostFailure('recamera.signature_rejected', stage,
          'The camera could not verify the application signature. Check that the publisher public key is trusted and that the signature matches the package.');
      }
      throw hostFailure('recamera.install_rejected', stage,
        'AppMgr rejected the installation. Check package compatibility and the installed application version.');
    }
    const receipt = JSON.parse(installed.body);
    if (receipt.installed !== true || receipt.signature?.verified !== true ||
        typeof receipt.id !== 'string' || !/^[a-z0-9-]{1,64}$/.test(receipt.id) ||
        typeof receipt.version !== 'string' || !/^[A-Za-z0-9.+-]{1,128}$/.test(receipt.version)) {
      throw new Error('Unexpected AppMgr receipt');
    }
    result = {appId: receipt.id, version: receipt.version, restarted: receipt.restarted === true};
  } catch (error) {
    failure = error instanceof FlashError ? error
      : error instanceof AdbDaemonWebUsbDevice.DeviceBusyError
        ? hostFailure('recamera.device_busy', stage, 'The camera USB debug interface is in use. Close the other ADB client and try again.', error)
        : stage === 'install'
          ? hostFailure('recamera.install_status_unknown', stage, 'Installation status is unknown. Check the app on the camera before retrying.')
          : hostFailure('recamera.' + stage + '_failed', stage, 'Could not ' + ({
            connect: 'connect to the camera over USB.',
            stage: 'prepare the camera for transfer.',
            upload: 'transfer the signed application to the camera.',
          }[stage]), error);
  } finally {
    // If the transport was lost during installation, AppMgr may still need the files.
    if (adb && directory && !installPending) {
      try {
        const cleanup = await shell(adb,
          `cd '${directory}' && { if test -f app.tar.gz; then unlink app.tar.gz || exit 1; fi; ` +
          `if test -f app.tar.gz.sig; then unlink app.tar.gz.sig || exit 1; fi; } && cd / && rmdir '${directory}'`);
        if (cleanup.status !== 0) throw new Error('App package cleanup failed');
      } catch (error) {
        cleanupWarning = hostFailure('recamera.cleanup_failed', 'cleanup', 'Could not remove the staged files from the camera.', error);
      }
    }
    try {
      if (transport) await transport.close();
      else if (device?.raw.opened) await device.raw.close();
    } catch (error) {
      cleanupWarning ??= hostFailure('recamera.close_failed', 'cleanup', 'Could not close the USB connection.', error);
    }
  }
  if (failure) {
    if (!cleanupWarning) throw failure;
    throw new FlashError({code:failure.code, stage:failure.stage, message:failure.message, cleanup:cleanupWarning}, {cause:failure});
  }
  return {...result!, ...(cleanupWarning ? {cleanupWarning} : {})};
}
