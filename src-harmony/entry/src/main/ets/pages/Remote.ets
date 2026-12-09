import { common } from '@kit.AbilityKit';
import { webview } from '@kit.ArkWeb';
import { window } from '@kit.ArkUI';
import { deviceInfo } from '@kit.BasicServicesKit';
import { fileIo, fileUri, picker } from '@kit.CoreFileKit';
import { scanBarcode, scanCore } from '@kit.ScanKit';
import { asset } from '@kit.AssetStoreKit';
import { util } from '@kit.ArkTS';
import remote from 'libhghub_remote.so';
import { discover, RemoteDevice } from '../Discovery';
import { remoteSpeech } from '../Speech';

interface Command {
  kind: string;
  refresh?: boolean;
}

interface Args<Params = WebDavConnection> {
  command?: Command;
  landscape?: boolean;
  light?: boolean;
  msg?: string;
  action?: string;
  params?: Params;
}

interface Invocation<Params = WebDavConnection> {
  name: string;
  args: Args<Params>;
}

interface Discovery {
  Ok?: RemoteDevice[];
  Err?: string;
}

interface Platform {
  storage: string;
  name: string;
  discovery: Discovery;
}

interface Request<Params> {
  platform: Platform;
  command: Invocation<Params>;
}

interface Link { link: string }
interface TextReply { text: string }
interface Ok { ok: boolean; value: Object }
interface Failure { code: string; message: string }
interface ErrorReply { ok: boolean; error: Failure }
interface WebDavConnection { url: string; username: string; password: string }
interface SavedConnection { saved: boolean }
interface ProxyFileInput { kind: string; name: string; yaml: string }
interface ProxyFileParams { input: ProxyFileInput }
const webdavAlias = new util.TextEncoder().encodeInto('webdav-connection');
const geoDataFiles: string[] = ['Country.mmdb', 'ASN.mmdb', 'geosite.dat'];

class Bridge {
  private static geoDataReady?: Promise<void>;
  private discovering?: Promise<RemoteDevice[]>;
  private context: common.UIAbilityContext;

  constructor(context: common.UIAbilityContext) {
    this.context = context;
  }

  async execute(json: string): Promise<string> {
    try {
      const command: Invocation = JSON.parse(json) as Invocation;
      switch (command.name) {
        case 'phone_remote': {
          if (!command.args.command) throw new Error('缺少遥控请求。');
          const local = await this.phone(command.args.command);
          if (local !== undefined) return this.ok(local);
          const refresh = command.args.command.kind === 'list' && command.args.command.refresh === true;
          return await this.native(command, refresh);
        }
        case 'plugin:app|exit':
          await this.context.terminateSelf();
          return this.ok(true);
        case 'debug_log':
          console.error(command.args.msg);
          return this.ok(true);
        case 'set_orientation': {
          const host = await window.getLastWindow(this.context);
          await host.setPreferredOrientation(command.args.landscape ? window.Orientation.AUTO_ROTATION_LANDSCAPE : window.Orientation.PORTRAIT);
          return this.ok(true);
        }
        case 'set_system_bars': {
          const host = await window.getLastWindow(this.context);
          const foreground = command.args.light ? '#191919' : '#F5F5F5';
          await host.setWindowSystemBarProperties({
            statusBarColor: '#00000000',
            navigationBarColor: '#00000000',
            statusBarContentColor: foreground,
            navigationBarContentColor: foreground,
          });
          return this.ok(true);
        }
        case 'pick_plugin_files':
          return this.ok(await this.pickFiles());
        case 'pick_proxy_yaml':
          return await this.pickProxyYaml();
        case 'hpp_manage':
          return await this.manage(command);
        case 'open_url':
        case 'open_external_media': {
          const result = await this.native(command);
          const reply = JSON.parse(result) as Ok;
          if (!reply.ok) return result;
          await this.context.startAbility({ action: 'ohos.want.action.viewData', uri: reply.value as string });
          return this.ok(true);
        }
        default:
          return await this.native(command);
      }
    } catch (cause) {
      const reply: ErrorReply = { ok: false, error: { code: 'unavailable', message: cause.message || 'FreeTV 操作失败。' } };
      return JSON.stringify(reply);
    }
  }

  private async manage(command: Invocation): Promise<string> {
    if (command.args.action === 'sync.connection') {
      try {
        const query: asset.AssetMap = new Map<asset.Tag, asset.Value>();
        query.set(asset.Tag.ALIAS, webdavAlias);
        query.set(asset.Tag.RETURN_TYPE, asset.ReturnType.ALL);
        const matches = await asset.query(query);
        const secret = matches[0]?.get(asset.Tag.SECRET);
        if (!secret) return '{"ok":true,"value":null}';
        const stored = util.TextDecoder.create('utf-8').decodeToString(secret as Uint8Array);
        return this.ok(JSON.parse(stored) as WebDavConnection);
      } catch (cause) {
        if (cause.code === asset.ErrorCode.NOT_FOUND) return '{"ok":true,"value":null}';
        throw new Error('无法读取系统保存的 WebDAV 连接。');
      }
    }
    const result = await this.native(command);
    const connection = command.args.params;
    if (command.args.action !== 'sync.test' || !connection || !(JSON.parse(result) as Ok).ok) return result;
    const reply: SavedConnection = { saved: true };
    try {
      const stored: WebDavConnection = {
        url: connection.url.trim(),
        username: connection.username,
        password: connection.password,
      };
      const entry: asset.AssetMap = new Map<asset.Tag, asset.Value>();
      entry.set(asset.Tag.ALIAS, webdavAlias);
      entry.set(asset.Tag.SECRET, new util.TextEncoder().encodeInto(JSON.stringify(stored)));
      entry.set(asset.Tag.ACCESSIBILITY, asset.Accessibility.DEVICE_UNLOCKED);
      entry.set(asset.Tag.SYNC_TYPE, asset.SyncType.NEVER);
      entry.set(asset.Tag.CONFLICT_RESOLUTION, asset.ConflictResolution.OVERWRITE);
      await asset.add(entry);
    } catch {
      reply.saved = false;
    }
    return this.ok(reply);
  }

  private async phone(command: Command): Promise<Object | undefined> {
    switch (command.kind) {
        case 'scanCamera':
          return await this.scan();
        case 'voiceStatus':
          return remoteSpeech.status(this.context);
        case 'voicePrepare':
          await remoteSpeech.prepare(this.context);
          return true;
        case 'voiceProgress':
          return remoteSpeech.progress(this.context);
        case 'voiceListen': {
          const reply: TextReply = { text: await remoteSpeech.listen(this.context) };
          return reply;
        }
        case 'voiceStop':
          remoteSpeech.stop();
          return true;
        case 'voiceCancel':
          remoteSpeech.cancel();
          return true;
        case 'voiceSettings':
          await remoteSpeech.settings(this.context);
          return true;
        default:
          return undefined;
    }
  }

  private async native<Params>(command: Invocation<Params>, refresh: boolean = false,
    execute: (request: string) => Promise<string> = remote.execute): Promise<string> {
    if (command.name === 'hpp_manage') {
      if (!Bridge.geoDataReady) {
        Bridge.geoDataReady = this.installGeoData().catch((cause: Error) => {
          console.error(`无法读取安装包中的地理规则库：${cause.message}`);
        });
      }
      await Bridge.geoDataReady;
    }
    const result: Discovery = refresh ? await this.discover() : { Ok: [] };
    const request: Request<Params> = {
      platform: { storage: this.context.filesDir, name: deviceInfo.marketName || deviceInfo.productModel, discovery: result },
      command,
    };
    return await execute(JSON.stringify(request));
  }

  private async installGeoData(): Promise<void> {
    const dir = `${this.context.filesDir}/proxy-geodata`;
    if (!await fileIo.access(dir)) await fileIo.mkdir(dir);
    for (const name of geoDataFiles) {
      const destination = `${dir}/${name}`;
      if (await fileIo.access(destination)) continue;
      const bytes = await this.context.resourceManager.getRawFileContent(`proxy-geodata/${name}`);
      const temporary = `${destination}.tmp`;
      try {
        const file = await fileIo.open(temporary, fileIo.OpenMode.CREATE | fileIo.OpenMode.WRITE_ONLY | fileIo.OpenMode.TRUNC);
        try {
          const data = bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength);
          if (await fileIo.write(file.fd, data) !== bytes.byteLength) throw new Error(`未能完整写入 ${name}`);
        } finally {
          await fileIo.close(file);
        }
        await fileIo.rename(temporary, destination);
      } finally {
        if (await fileIo.access(temporary)) await fileIo.unlink(temporary);
      }
    }
  }

  private async pickProxyYaml(): Promise<string> {
    const options = new picker.DocumentSelectOptions();
    options.maxSelectNumber = 1;
    options.fileSuffixFilters = ['代理配置或节点列表|.yml,.yaml,.txt'];
    const selected = await new picker.DocumentViewPicker(this.context).select(options);
    if (selected.length === 0) return '{"ok":true,"value":null}';

    const file = await fileIo.open(selected[0], fileIo.OpenMode.READ_ONLY);
    let yaml: string;
    try {
      const size = (await fileIo.stat(file.fd)).size;
      if (size > 2 * 1024 * 1024) throw new Error('代理配置超过 2 MiB。');
      const buffer = new ArrayBuffer(size + 1);
      const count = await fileIo.read(file.fd, buffer);
      if (count !== size) throw new Error('未能完整读取代理文件。');
      yaml = util.TextDecoder.create('utf-8', { fatal: true }).decodeToString(new Uint8Array(buffer, 0, count));
    } finally {
      await fileIo.close(file);
    }

    return await this.native<ProxyFileParams>({
      name: 'hpp_manage',
      args: { action: 'proxy.prepare', params: { input: { kind: 'yaml', name: '本地代理文件', yaml } } },
    }, false, remote.prepareProxyImport);
  }

  private async pickFiles(): Promise<string[]> {
    const options = new picker.DocumentSelectOptions();
    options.maxSelectNumber = 32;
    options.fileSuffixFilters = ['插件或配置文件|.js,.mjs,.json'];
    const selected = await new picker.DocumentViewPicker(this.context).select(options);
    if (selected.length === 0) return [];
    const destination = `${this.context.filesDir}/imports/${Date.now()}`;
    await fileIo.mkdir(destination, true);
    const paths: string[] = [];
    for (const uri of selected) {
      const name = new fileUri.FileUri(uri).name;
      if (!name || name.includes('/') || name === '.' || name === '..') throw new Error('文件名无效。');
      const file = await fileIo.open(uri, fileIo.OpenMode.READ_ONLY);
      try {
        if ((await fileIo.stat(file.fd)).size > 16 * 1024 * 1024) throw new Error('所选文件超过 16 MiB。');
        const path = `${destination}/${name}`;
        if (paths.includes(path)) throw new Error('请分开导入同名文件。');
        await fileIo.copyFile(file.fd, path);
        paths.push(path);
      } finally { await fileIo.close(file); }
    }
    return paths;
  }

  close(): void {
    remoteSpeech.close();
  }

  private ok(value: Object): string {
    const reply: Ok = { ok: true, value };
    return JSON.stringify(reply);
  }

  private async discover(): Promise<Discovery> {
    if (!this.discovering) this.discovering = discover(this.context);
    try { return { Ok: await this.discovering }; }
    catch (cause) { return { Err: cause.message || '局域网发现失败，可扫描电视二维码。' }; }
    finally { this.discovering = undefined; }
  }

  private async scan(): Promise<Link> {
    try {
      const result = await scanBarcode.startScanForResult(this.context, { scanTypes: [scanCore.ScanType.QR_CODE] });
      return { link: result.originalValue };
    } catch (cause) {
      if (cause.code === 1000500002) return { link: '' };
      throw new Error(`无法启动扫码（${cause.code}）。也可以粘贴二维码中的链接。`);
    }
  }
}

const LOCAL_PAGE = 'resource://rawfile/remote.html';

@Entry
@Component
struct Remote {
  private controller = new webview.WebviewController();
  private context = this.getUIContext().getHostContext() as common.UIAbilityContext;
  private bridge = new Bridge(this.context);
  private hostWindow?: window.Window;
  private pageReady: boolean = false;
  private floatingNavigation: boolean = false;
  private onInsetsChanged = (event: window.AvoidAreaOptions): void => {
    if (event.type !== window.AvoidAreaType.TYPE_KEYBOARD) this.publishInsets();
  };

  aboutToAppear(): void {
    window.getLastWindow(this.context).then(async (host: window.Window) => {
      this.hostWindow = host;
      host.on('avoidAreaChange', this.onInsetsChanged);
      if (deviceInfo.sdkApiVersion >= 26 && canIUse('SystemCapability.Window.SessionManager')) {
        try {
          await host.setFloatNavigationAvoidAreaEnabled(true);
          this.floatingNavigation = true;
        } catch (cause) {
          console.warn(`读取三键导航区域失败：${cause.message}`);
        }
      }
      this.publishInsets();
    }).catch((error: Error) => console.error(`无法读取鸿蒙窗口：${error.message}`));
  }

  private publishInsets(): void {
    const host = this.hostWindow;
    if (!this.pageReady || !host) return;
    const system = host.getWindowAvoidArea(window.AvoidAreaType.TYPE_SYSTEM).bottomRect.height;
    const indicator = host.getWindowAvoidArea(window.AvoidAreaType.TYPE_NAVIGATION_INDICATOR).bottomRect.height;
    const floating = this.floatingNavigation ? host.getWindowAvoidArea(window.AvoidAreaType.TYPE_FLOAT_NAVIGATION).bottomRect.height : 0;
    const ui = this.getUIContext();
    const inset = system > 0 || floating > 0
      ? ui.px2vp(Math.max(system, indicator, floating)) + 8
      : Math.max(ui.px2vp(indicator) + 4, 8);
    this.controller.runJavaScript(`document.documentElement.style.setProperty('--mobile-dock-inset', '${inset}px')`);
  }

  aboutToDisappear(): void {
    this.pageReady = false;
    this.hostWindow?.off('avoidAreaChange', this.onInsetsChanged);
    this.bridge.close();
  }

  onBackPress(): boolean {
    this.controller.runJavaScript('window.dispatchEvent(new Event("app:back-button"))');
    return true;
  }

  build() {
    Column() {
      Web({ src: LOCAL_PAGE, controller: this.controller })
        .width('100%')
        .height('100%')
        .backgroundColor('#101010')
        .javaScriptAccess(true)
        .fileAccess(false)
        .domStorageAccess(true)
        .onLoadIntercept(event => event.data.isMainFrame() && event.data.getRequestUrl() !== LOCAL_PAGE)
        .onPageEnd(() => {
          this.pageReady = true;
          this.publishInsets();
        })
        .javaScriptProxy({
          object: this.bridge,
          name: 'HGhubHarmony',
          methodList: ['execute'],
          controller: this.controller,
          permission: '{"javascriptProxyPermission":{"urlPermissionList":[{"scheme":"resource","host":"rawfile","port":"","path":"/remote.html"}]}}',
        })
    }.width('100%').height('100%').backgroundColor('#101010')
  }
}
