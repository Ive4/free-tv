import CryptoKit
import Foundation
import Network
import Security
import Tauri
import UIKit

private let serviceType = "_hghub-remote._tcp"
private let keyName = "com.hghub.player.remote-install-p256"

private final class DiagnosticExport: NSObject, UIDocumentPickerDelegate {
    let invoke: Invoke
    let clear: () -> Void

    init(invoke: Invoke, clear: @escaping () -> Void) {
        self.invoke = invoke
        self.clear = clear
    }

    func documentPicker(_ controller: UIDocumentPickerViewController, didPickDocumentsAt urls: [URL]) {
        invoke.resolve(!urls.isEmpty)
        clear()
    }

    func documentPickerWasCancelled(_ controller: UIDocumentPickerViewController) {
        invoke.resolve(false)
        clear()
    }
}

final class RemotePlatform: Plugin {
    private var discovery: TVDiscovery?
    private var scan: RemoteScanner?
    private let speech = RemoteSpeech()
    private let background = BackgroundPlayback()
    private var diagnosticExport: DiagnosticExport?
    private let identityLock = NSLock()

    private func dataDirectory() throws -> URL {
        let base = try FileManager.default.url(for: .applicationSupportDirectory, in: .userDomainMask,
                                               appropriateFor: nil, create: true)
        var directory = base.appendingPathComponent("remote", isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        var flags = URLResourceValues()
        flags.isExcludedFromBackup = true
        try directory.setResourceValues(flags)
        return directory
    }

    @objc func remoteStorage(_ invoke: Invoke) {
        do { invoke.resolve(["path": try dataDirectory().path]) }
        catch { invoke.reject(error.localizedDescription) }
    }

    @objc func deviceName(_ invoke: Invoke) {
        DispatchQueue.main.async { invoke.resolve(["name": UIDevice.current.name]) }
    }

    @objc func stageBackgroundPlayback(_ invoke: Invoke) {
        do {
            let args = try invoke.parseArgs(BackgroundPlaybackInput.self)
            DispatchQueue.main.async {
                self.background.stage(args)
                invoke.resolve(nil as String?)
            }
        } catch { invoke.reject("后台播放参数无效") }
    }

    @objc func finishBackgroundPlayback(_ invoke: Invoke) {
        do {
            let key = try invoke.parseArgs(BackgroundPlaybackKey.self)
            DispatchQueue.main.async {
                invoke.resolve(self.background.finish(key))
            }
        } catch { invoke.reject("后台播放会话无效") }
    }

    @objc func exportPlaybackDiagnostics(_ invoke: Invoke) {
        struct Arguments: Decodable { let path: String }
        do {
            let args = try invoke.parseArgs(Arguments.self)
            DispatchQueue.main.async {
                guard self.diagnosticExport == nil, let parent = Self.visibleController() else {
                    invoke.reject("无法打开诊断文件保存窗口")
                    return
                }
                let picker = UIDocumentPickerViewController(forExporting: [URL(fileURLWithPath: args.path)], asCopy: true)
                let export = DiagnosticExport(invoke: invoke) { [weak self] in self?.diagnosticExport = nil }
                self.diagnosticExport = export
                picker.delegate = export
                picker.modalPresentationStyle = .fullScreen
                parent.present(picker, animated: true)
            }
        } catch { invoke.reject("诊断文件路径无效") }
    }

    @objc func discover(_ invoke: Invoke) {
        DispatchQueue.main.async {
            self.discovery?.finish()
            self.discovery = TVDiscovery(invoke)
            self.discovery?.start()
        }
    }

    @objc func sign(_ invoke: Invoke) {
        struct Arguments: Decodable { let payload: String }
        do {
            let input = try invoke.parseArgs(Arguments.self).payload
            guard let payload = Data(base64URL: input) else {
                invoke.reject("手机签名数据无效。")
                return
            }
            identityLock.lock()
            defer { identityLock.unlock() }
            let key = try installationKey()
            let signature = try key.signature(for: payload).derRepresentation
            invoke.resolve(["public_key": key.publicKey.x963Representation.base64URL,
                            "signature": signature.base64URL])
        } catch {
            invoke.reject("无法使用手机安装身份。" + error.localizedDescription)
        }
    }

    private func installationKey() throws -> P256.Signing.PrivateKey {
        let marker = try dataDirectory().appendingPathComponent("install")
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: keyName,
            kSecAttrAccount as String: "device"
        ]
        if !FileManager.default.fileExists(atPath: marker.path) {
            let deleted = SecItemDelete(query as CFDictionary)
            guard deleted == errSecSuccess || deleted == errSecItemNotFound else { throw KeychainFailure(deleted) }
            let key = P256.Signing.PrivateKey()
            var entry = query
            entry[kSecAttrAccessible as String] = kSecAttrAccessibleWhenUnlockedThisDeviceOnly
            entry[kSecAttrSynchronizable as String] = false
            entry[kSecValueData as String] = key.rawRepresentation
            let result = SecItemAdd(entry as CFDictionary, nil)
            guard result == errSecSuccess else { throw KeychainFailure(result) }
            try Data([1]).write(to: marker, options: .atomic)
            return key
        }
        var lookup = query
        lookup[kSecReturnData as String] = true
        lookup[kSecMatchLimit as String] = kSecMatchLimitOne
        var value: CFTypeRef?
        let status = SecItemCopyMatching(lookup as CFDictionary, &value)
        guard status == errSecSuccess, let data = value as? Data else { throw KeychainFailure(status) }
        return try P256.Signing.PrivateKey(rawRepresentation: data)
    }

    @objc func scanQr(_ invoke: Invoke) {
        DispatchQueue.main.async {
            guard self.scan == nil else {
                invoke.reject("正在扫描。")
                return
            }
            AVCameraPermission.request { allowed in
                guard allowed else {
                    invoke.reject("相机未授权，可以粘贴扫码链接。")
                    return
                }
                guard let parent = Self.visibleController() else {
                    invoke.reject("无法打开相机。")
                    return
                }
                let scanner = RemoteScanner { [weak self] link in
                    self?.scan = nil
                    if let link = link { invoke.resolve(["link": link]) }
                    else { invoke.resolve() }
                }
                self.scan = scanner
                scanner.modalPresentationStyle = .fullScreen
                parent.present(scanner, animated: true)
            }
        }
    }

    private static func visibleController() -> UIViewController? {
        var controller = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
            .filter { $0.activationState == .foregroundActive }
            .flatMap { $0.windows }.first { $0.isKeyWindow }?.rootViewController
        while let presented = controller?.presentedViewController { controller = presented }
        return controller
    }

    @objc func voiceStatus(_ invoke: Invoke) { DispatchQueue.main.async { self.speech.status(invoke) } }
    @objc func voicePrepare(_ invoke: Invoke) { DispatchQueue.main.async { self.speech.prepare(invoke) } }
    @objc func voiceListen(_ invoke: Invoke) { DispatchQueue.main.async { self.speech.listen(invoke) } }
    @objc func voiceProgress(_ invoke: Invoke) { DispatchQueue.main.async { self.speech.progress(invoke) } }
    @objc func voiceStop(_ invoke: Invoke) { DispatchQueue.main.async { self.speech.stop(); invoke.resolve() } }
    @objc func voiceCancel(_ invoke: Invoke) { DispatchQueue.main.async { self.speech.cancel(); invoke.resolve() } }
    @objc func voiceSettings(_ invoke: Invoke) {
        DispatchQueue.main.async {
            UIApplication.shared.open(URL(string: UIApplication.openSettingsURLString)!)
            invoke.resolve()
        }
    }
}

private struct KeychainFailure: LocalizedError {
    let status: OSStatus
    init(_ status: OSStatus) { self.status = status }
    var errorDescription: String? { SecCopyErrorMessageString(status, nil) as String? }
}

extension Data {
    init?(base64URL: String) {
        let normal = base64URL.replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/")
        self.init(base64Encoded: normal + String(repeating: "=", count: (4 - normal.count % 4) % 4))
    }

    var base64URL: String {
        base64EncodedString().replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_").replacingOccurrences(of: "=", with: "")
    }
}

private final class TVDiscovery: NSObject, NetServiceDelegate {
    private let invoke: Invoke
    private var browser: NWBrowser?
    private var services: [NWEndpoint: NetService] = [:]
    private var devices: [NWEndpoint: [String: String]] = [:]
    private var finished = false

    init(_ invoke: Invoke) { self.invoke = invoke }

    func start() {
        let parameters = NWParameters.tcp
        parameters.includePeerToPeer = false
        let browser = NWBrowser(for: .bonjour(type: serviceType, domain: "local."), using: parameters)
        self.browser = browser
        browser.stateUpdateHandler = { [weak self] state in
            if case .failed(let error) = state { self?.finish(error.localizedDescription) }
            if case .waiting(let error) = state { self?.finish("请在系统设置允许 FreeTV 访问局域网。" + error.localizedDescription) }
        }
        browser.browseResultsChangedHandler = { [weak self] results, _ in
            self?.update(results)
        }
        browser.start(queue: .main)
        DispatchQueue.main.asyncAfter(deadline: .now() + 3) { [weak self] in self?.finish() }
    }

    private func update(_ results: Set<NWBrowser.Result>) {
        guard !finished else { return }
        let endpoints = Set(results.map { $0.endpoint })
        for key in Array(services.keys) where !endpoints.contains(key) {
            services.removeValue(forKey: key)?.stop()
            devices.removeValue(forKey: key)
        }
        for endpoint in endpoints.prefix(32) where services[endpoint] == nil {
            guard case let .service(name, type, domain, _) = endpoint else { continue }
            let service = NetService(domain: domain, type: type, name: name)
            services[endpoint] = service
            service.delegate = self
            service.resolve(withTimeout: 2)
        }
    }

    func netServiceDidResolveAddress(_ sender: NetService) {
        guard !finished, let endpoint = services.first(where: { $0.value === sender })?.key,
              let txt = sender.txtRecordData(), sender.port > 0 else { return }
        let record = NetService.dictionary(fromTXTRecord: txt)
        guard let id = record["id"].flatMap({ String(data: $0, encoding: .utf8) }),
              record["v"] == Data([49]) else { return }
        let name = record["name"].flatMap { String(data: $0, encoding: .utf8) } ?? sender.name
        guard let address = sender.addresses?.compactMap(ipv4).first else { return }
        devices[endpoint] = ["id": id, "name": name, "address": address + ":" + String(sender.port)]
    }

    private func ipv4(_ data: Data) -> String? {
        guard data.count >= MemoryLayout<sockaddr_in>.size else { return nil }
        return data.withUnsafeBytes { bytes -> String? in
            var address = bytes.loadUnaligned(as: sockaddr_in.self)
            guard Int32(address.sin_family) == AF_INET else { return nil }
            var result = [CChar](repeating: 0, count: Int(INET_ADDRSTRLEN))
            guard inet_ntop(AF_INET, &address.sin_addr, &result, socklen_t(result.count)) != nil else { return nil }
            return String(cString: result)
        }
    }

    func finish(_ failure: String? = nil) {
        guard !finished else { return }
        finished = true
        browser?.cancel()
        browser = nil
        services.values.forEach { $0.stop() }
        services.removeAll()
        if let failure = failure { invoke.reject(failure) }
        else { invoke.resolve(["devices": Array(devices.values)]) }
    }
}

@_cdecl("init_plugin_hghub_remote")
func initPlugin() -> Plugin { RemotePlatform() }
