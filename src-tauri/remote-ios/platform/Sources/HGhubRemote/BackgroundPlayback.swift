import AVFoundation
import Foundation
import MediaPlayer
import UIKit

struct BackgroundPlaybackKey: Decodable {
    let sessionId: String
    let version: UInt64
    let stamp: UInt64
}

struct BackgroundPlaybackInput: Decodable {
    let sessionId: String
    let version: UInt64
    let url: URL
    let title: String
    let positionSec: Double
    let rate: Double
    let volume: Double
    let paused: Bool
    let activate: Bool
    let stamp: UInt64

    func matches(_ key: BackgroundPlaybackKey) -> Bool {
        sessionId == key.sessionId && version == key.version
    }

    var key: BackgroundPlaybackKey { BackgroundPlaybackKey(sessionId: sessionId, version: version, stamp: stamp) }
}

struct BackgroundPlaybackSnapshot: Encodable {
    let sessionId: String
    let version: UInt64
    let positionSec: Double
    let rate: Double
    let paused: Bool
    let stopped: Bool
    let error: String?
}

final class BackgroundPlayback {
    private var latestStamp: UInt64 = 0
    private var pending: BackgroundPlaybackInput?
    private var active: BackgroundPlaybackInput?
    private var terminal: (BackgroundPlaybackInput, BackgroundPlaybackSnapshot)?
    private var player: AVPlayer?
    private var itemStatus: NSKeyValueObservation?
    private var mediaCommands: [(MPRemoteCommand, Any)] = []
    private var observers: [NSObjectProtocol] = []
    private var paused = true

    init() {
        let center = NotificationCenter.default
        observers.append(center.addObserver(forName: UIApplication.didEnterBackgroundNotification,
                                              object: nil, queue: .main) { [weak self] _ in self?.begin() })
        observers.append(center.addObserver(forName: UIApplication.didBecomeActiveNotification,
                                              object: nil, queue: .main) { [weak self] _ in self?.returnToForeground() })
    }

    deinit {
        observers.forEach { NotificationCenter.default.removeObserver($0) }
        player?.pause()
        mediaCommands.forEach { $0.0.removeTarget($0.1) }
    }

    func stage(_ input: BackgroundPlaybackInput) {
        guard input.stamp >= latestStamp else { return }
        latestStamp = input.stamp
        pending = input
        if input.activate && UIApplication.shared.applicationState == .background { begin() }
    }

    private func begin() {
        guard let input = pending, !input.paused, active?.matches(input.key) != true else { return }
        stopPlayer()
        do {
            let audio = AVAudioSession.sharedInstance()
            try audio.setCategory(.playback, mode: .moviePlayback)
            try audio.setActive(true)
        } catch {
            terminal = (input, snapshot(input, position: input.positionSec, paused: true,
                                       stopped: false, error: "无法启用系统音频会话"))
            pending = nil
            return
        }
        let item = AVPlayerItem(url: input.url)
        let player = AVPlayer(playerItem: item)
        self.player = player
        active = input
        paused = false
        player.volume = Float(input.volume)
        itemStatus = item.observe(\.status) { [weak self] item, _ in
            if item.status == .failed { DispatchQueue.main.async { self?.failed(input.key) } }
        }
        player.seek(to: CMTime(seconds: input.positionSec, preferredTimescale: 1000)) { [weak self] _ in
            DispatchQueue.main.async {
                guard let self = self, self.active?.matches(input.key) == true, !self.paused else { return }
                self.player?.playImmediately(atRate: Float(input.rate))
                self.updateNowPlaying()
            }
        }
        configureCommands()
        updateNowPlaying()
    }

    private func configureCommands() {
        let controls = MPRemoteCommandCenter.shared()
        let play = controls.playCommand.addTarget { [weak self] _ in
            DispatchQueue.main.async {
                guard let self = self, let current = self.active else { return }
                self.paused = false
                self.player?.playImmediately(atRate: Float(current.rate))
                self.updateNowPlaying()
            }
            return .success
        }
        let pause = controls.pauseCommand.addTarget { [weak self] _ in
            DispatchQueue.main.async {
                self?.paused = true
                self?.player?.pause()
                self?.updateNowPlaying()
            }
            return .success
        }
        let stop = controls.stopCommand.addTarget { [weak self] _ in
            DispatchQueue.main.async {
                guard let self = self, let current = self.active else { return }
                self.terminal = (current, self.result(current, stopped: true, error: nil))
                self.pending = nil
                self.stopPlayer()
            }
            return .success
        }
        mediaCommands = [(controls.playCommand, play), (controls.pauseCommand, pause), (controls.stopCommand, stop)]
    }

    private func updateNowPlaying() {
        guard let current = active else { return }
        var info: [String: Any] = [MPMediaItemPropertyTitle: current.title,
                                  MPNowPlayingInfoPropertyElapsedPlaybackTime: position(current),
                                  MPNowPlayingInfoPropertyPlaybackRate: paused ? 0 : current.rate]
        if let duration = player?.currentItem?.duration.seconds, duration.isFinite {
            info[MPMediaItemPropertyPlaybackDuration] = duration
        }
        MPNowPlayingInfoCenter.default().nowPlayingInfo = info
    }

    private func position(_ input: BackgroundPlaybackInput) -> Double {
        let value = player?.currentTime().seconds ?? input.positionSec
        return value.isFinite ? value : input.positionSec
    }

    private func snapshot(_ input: BackgroundPlaybackInput, position: Double, paused: Bool,
                          stopped: Bool, error: String?) -> BackgroundPlaybackSnapshot {
        BackgroundPlaybackSnapshot(sessionId: input.sessionId, version: input.version, positionSec: position,
                                   rate: input.rate, paused: paused, stopped: stopped, error: error)
    }

    private func result(_ input: BackgroundPlaybackInput, stopped: Bool, error: String?) -> BackgroundPlaybackSnapshot {
        snapshot(input, position: position(input), paused: paused || stopped || error != nil ||
                    player?.timeControlStatus == .paused, stopped: stopped, error: error)
    }

    private func failed(_ key: BackgroundPlaybackKey) {
        guard let current = active, current.matches(key) else { return }
        terminal = (current, result(current, stopped: false, error: "后台播放读取媒体失败"))
        pending = nil
        stopPlayer()
    }

    private func returnToForeground() {
        guard let current = active else { return }
        terminal = (current, result(current, stopped: false, error: nil))
        pending = nil
        stopPlayer()
    }

    func finish(_ key: BackgroundPlaybackKey) -> BackgroundPlaybackSnapshot? {
        latestStamp = max(latestStamp, key.stamp)
        if let pending = pending, pending.matches(key), pending.stamp <= key.stamp { self.pending = nil }
        if let current = active, current.matches(key), current.stamp <= key.stamp {
            let response = result(current, stopped: false, error: nil)
            stopPlayer()
            return response
        }
        if let previous = terminal, previous.0.matches(key), previous.0.stamp <= key.stamp {
            terminal = nil
            return previous.1
        }
        return nil
    }

    private func stopPlayer() {
        guard player != nil else { return }
        active = nil
        itemStatus = nil
        player?.pause()
        player?.replaceCurrentItem(with: nil)
        player = nil
        mediaCommands.forEach { $0.0.removeTarget($0.1) }
        mediaCommands.removeAll()
        MPNowPlayingInfoCenter.default().nowPlayingInfo = nil
        try? AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
    }
}
