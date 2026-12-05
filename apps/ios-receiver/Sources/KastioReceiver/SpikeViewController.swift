// SPDX-License-Identifier: GPL-3.0-or-later

import CKastio
import UIKit

/// Phase I2 spike: proves the Rust core runs on the iPad and that a source
/// reaches a loopback listener through usbmuxd. No decoding yet; it accepts
/// every `select` and counts what arrives.
final class SpikeViewController: UIViewController, ReceiverDelegate {
    private let receiver = Receiver()
    private let label = UILabel()

    private var state: Int32 = -1
    private var select = ""
    private var video = (frames: 0, keys: 0, configs: 0, bytes: 0)
    private var audio = (frames: 0, bytes: 0)
    private var lastError = ""
    private var listenError: String?
    private var readyStatus = "-"

    // Capabilities of the spike: what the A7 decodes for sure.
    private static let capabilities = """
    {"video":[{"codec":"h264","profile":"high","maxWidth":1920,"maxHeight":1080,"maxFps":30}],
     "audio":[{"codec":"aac-lc","rates":[48000],"channels":2}]}
    """

    override var prefersStatusBarHidden: Bool { true }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = .black
        label.translatesAutoresizingMaskIntoConstraints = false
        label.font = UIFont(name: "Menlo", size: 18) ?? UIFont.systemFont(ofSize: 18)
        label.textColor = .white
        label.numberOfLines = 0
        view.addSubview(label)
        NSLayoutConstraint.activate([
            label.leadingAnchor.constraint(equalTo: view.leadingAnchor, constant: 32),
            label.trailingAnchor.constraint(equalTo: view.trailingAnchor, constant: -32),
            label.centerYAnchor.constraint(equalTo: view.centerYAnchor),
        ])
        receiver.delegate = self
        startListening()
        Timer.scheduledTimer(withTimeInterval: 0.5, repeats: true) { [weak self] _ in
            self?.render()
        }
    }

    private func startListening() {
        state = -1
        select = ""
        listenError = receiver.listen(name: UIDevice.current.name,
                                      capabilitiesJSON: Self.capabilities)
        render()
    }

    private func render() {
        let states = ["connected", "authenticating", "negotiating", "streaming", "closed"]
        let stateText = states.indices.contains(Int(state)) ? states[Int(state)] : "listening"
        label.text = """
        Kastio spike (phase I2)
        ABI version: \(Receiver.abiVersion)
        listen 127.0.0.1:\(UsbProfile.port): \(listenError ?? "ok")
        state: \(stateText)
        select: \(select.isEmpty ? "-" : select)
        ready status: \(readyStatus) (0 is ok)
        video: \(video.frames) frames, \(video.keys) key, \(video.configs) config, \(video.bytes) B
        audio: \(audio.frames) frames, \(audio.bytes) B
        last error: \(lastError.isEmpty ? "-" : lastError)
        """
    }

    // MARK: - ReceiverDelegate (library thread)

    func receiver(_ receiver: Receiver, didChangeState state: Int32) {
        DispatchQueue.main.async {
            self.state = state
            if state == KASTIO_STATE_CLOSED {
                // Listen again for the next cast.
                self.startListening()
            }
        }
    }

    func receiver(_ receiver: Receiver, didSelect json: String) {
        let id = (try? JSONSerialization.jsonObject(with: Data(json.utf8)))
            .flatMap { $0 as? [String: Any] }
            .flatMap { $0["selectId"] as? NSNumber }?
            .uint64Value
        let status = id.map { "\(receiver.ready(selectId: $0).rawValue)" } ?? "no selectId"
        DispatchQueue.main.async {
            self.select = json
            self.readyStatus = status
        }
    }

    func receiver(_ receiver: Receiver, didReceive type: UInt8, flags: UInt8, bytes: Int) {
        DispatchQueue.main.async {
            if type == UInt8(KASTIO_TYPE_VIDEO) {
                self.video.frames += 1
                self.video.bytes += bytes
                if flags & UInt8(KASTIO_FLAG_KEY) != 0 { self.video.keys += 1 }
                if flags & UInt8(KASTIO_FLAG_CONFIG) != 0 { self.video.configs += 1 }
            } else {
                self.audio.frames += 1
                self.audio.bytes += bytes
            }
        }
    }

    func receiver(_ receiver: Receiver, didFail code: Int32, message: String) {
        DispatchQueue.main.async { self.lastError = "\(code) \(message)" }
    }
}
