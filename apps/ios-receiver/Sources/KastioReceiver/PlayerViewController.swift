// SPDX-License-Identifier: GPL-3.0-or-later

import AVFoundation
import CKastio
import UIKit

/// Full-screen player: listens with the USB profile, plays what the computer
/// casts and reports latency back. While streaming, touches work the
/// computer's pointer (see "Input"); a three-finger tap shows or hides the
/// status line, as does a tap while nothing streams.
///
/// Timing follows the spec's "Timing and A/V sync": audio is released at its
/// render time and is the master clock; a picture is shown when the audio
/// heard reaches its timestamp, at once if it is more than 40 ms late, and
/// skipped if it is more than 150 ms late (keyframes are never skipped).
final class PlayerViewController: UIViewController, ReceiverDelegate {
    private static let showLateMicros: UInt64 = 40_000
    private static let skipLateMicros: UInt64 = 150_000
    /// No frame is held longer than this, whatever its timestamp says.
    private static let maxWaitMicros: UInt64 = 1_000_000
    /// The most the audio clock may differ from the schedule and still be
    /// followed; the spec's threshold for showing a late picture at once.
    private static let clockTrustMicros: Int64 = 40_000

    private let receiver = Receiver()
    private let video = VideoRenderer()
    private let audio = AudioPlayer()
    /// Decoders, the audio clock and the counters below live on this queue.
    private let media = DispatchQueue(label: "app.kastio.ipad.media", qos: .userInteractive)

    // On `media`.
    private var targetDelayMicros: UInt64 = 0
    private var videoLateMicros: UInt64 = 0
    private var audioLateMicros: UInt64 = 0
    private var lastVideoDeadline = DispatchTime(uptimeNanoseconds: 0)
    private var pictures = 0
    private var skipped = 0
    private var bytes = 0
    // Where the latency goes, over the last second (on `media`): the worst
    // time a picture took to arrive since capture, how far the sound runs
    // from its schedule (negative holds pictures back), and the average
    // wait for the sound clock.
    private var transitMaxMicros: Int64 = 0
    private var audioOffsetSum: Int64 = 0
    private var audioOffsetCount: Int64 = 0
    private var heldSum: UInt64 = 0

    // On main.
    private let status = UILabel()
    private let waiting = UILabel()
    private var state: Int32 = -1
    private var videoSize = "-"
    /// The picture's size in the select in force, which input positions span.
    private var pictureSize = CGSize.zero
    /// Where the last pan was, in view points, for the next scroll step.
    private var lastPan = CGPoint.zero
    /// Whether a drag pressed the button, so its end releases it.
    private var dragging = false
    private var listenError: String?
    private var lastError = ""
    private var line = ""

    /// What the iPad Air 1's decoder is asked to handle: 1440x1080 at 60 fps
    /// as tested (2026-12-05), and its own 2048x1536 screen, being tested
    /// (2026-12-08); a 1080p cast still asks only for 1440x1080.
    private static let capabilities = """
    {"video":[{"codec":"h264","profile":"high","maxWidth":2048,"maxHeight":1536,"maxFps":60}],
     "audio":[{"codec":"aac-lc","rates":[48000,44100],"channels":2}]}
    """

    override var prefersStatusBarHidden: Bool { true }
    override var prefersHomeIndicatorAutoHidden: Bool { true }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = .black
        video.layer.frame = view.bounds
        view.layer.addSublayer(video.layer)

        waiting.translatesAutoresizingMaskIntoConstraints = false
        waiting.font = UIFont.systemFont(ofSize: 28, weight: .medium)
        waiting.textColor = UIColor(white: 0.8, alpha: 1)
        waiting.textAlignment = .center
        waiting.numberOfLines = 0
        waiting.text = "Kastio\nWaiting for the computer"
        view.addSubview(waiting)

        status.translatesAutoresizingMaskIntoConstraints = false
        status.font = UIFont(name: "Menlo", size: 14) ?? UIFont.systemFont(ofSize: 14)
        status.textColor = .white
        status.backgroundColor = UIColor.black.withAlphaComponent(0.6)
        status.numberOfLines = 0
        view.addSubview(status)

        NSLayoutConstraint.activate([
            waiting.centerXAnchor.constraint(equalTo: view.centerXAnchor),
            waiting.centerYAnchor.constraint(equalTo: view.centerYAnchor),
            status.leadingAnchor.constraint(equalTo: view.leadingAnchor, constant: 12),
            status.trailingAnchor.constraint(lessThanOrEqualTo: view.trailingAnchor, constant: -12),
            status.bottomAnchor.constraint(equalTo: view.bottomAnchor, constant: -12),
        ])
        addInputGestures()

        receiver.delegate = self
        startListening()
        Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { [weak self] _ in
            self?.tick()
        }
    }

    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        video.layer.frame = view.bounds
        CATransaction.commit()
    }

    @objc private func toggleStatus() {
        status.isHidden.toggle()
    }

    // MARK: - Input (main)

    /// Touches become the computer's pointer: a tap clicks, a long press
    /// right-clicks, a one-finger drag holds the button down while it moves,
    /// and a two-finger drag scrolls. Positions are taken inside the picture
    /// as drawn (letterboxed), so they match what the computer shows.
    private func addInputGestures() {
        let statusTap = UITapGestureRecognizer(target: self, action: #selector(toggleStatus))
        statusTap.numberOfTouchesRequired = 3
        view.addGestureRecognizer(statusTap)

        let tap = UITapGestureRecognizer(target: self, action: #selector(tapped(_:)))
        view.addGestureRecognizer(tap)

        let hold = UILongPressGestureRecognizer(target: self, action: #selector(held(_:)))
        view.addGestureRecognizer(hold)

        let drag = UIPanGestureRecognizer(target: self, action: #selector(dragged(_:)))
        drag.minimumNumberOfTouches = 1
        drag.maximumNumberOfTouches = 1
        view.addGestureRecognizer(drag)

        let scroll = UIPanGestureRecognizer(target: self, action: #selector(scrolled(_:)))
        scroll.minimumNumberOfTouches = 2
        scroll.maximumNumberOfTouches = 2
        view.addGestureRecognizer(scroll)

        // A tap waits until it is clearly not a long press or a drag.
        tap.require(toFail: hold)
        tap.require(toFail: statusTap)
    }

    private var streaming: Bool { state == KASTIO_STATE_STREAMING }

    /// The rectangle the picture fills in the view.
    private var pictureRect: CGRect {
        guard pictureSize.width > 0, pictureSize.height > 0 else { return .zero }
        return AVMakeRect(aspectRatio: pictureSize, insideRect: view.bounds)
    }

    /// `point` as a position across the picture, 0 to 65535 on each axis;
    /// `nil` outside it unless `clamp`, which pulls it to the nearest edge.
    private func position(_ point: CGPoint, clamp: Bool = false) -> (UInt16, UInt16)? {
        let rect = pictureRect
        guard rect.width > 0, rect.height > 0 else { return nil }
        if !clamp && !rect.contains(point) { return nil }
        func along(_ v: CGFloat, _ start: CGFloat, _ size: CGFloat) -> UInt16 {
            let scaled = ((v - start) / size * 65536).rounded(.down)
            return UInt16(min(max(scaled, 0), 65535))
        }
        return (along(point.x, rect.minX, rect.width), along(point.y, rect.minY, rect.height))
    }

    private func click(at point: CGPoint, button: Int32) {
        guard let (x, y) = position(point) else { return }
        receiver.sendInput(kind: KASTIO_INPUT_MOVE, x: x, y: y)
        receiver.sendInput(kind: KASTIO_INPUT_PRESS, button: button, x: x, y: y)
        receiver.sendInput(kind: KASTIO_INPUT_RELEASE, button: button, x: x, y: y)
    }

    @objc private func tapped(_ gesture: UITapGestureRecognizer) {
        guard streaming else { return toggleStatus() }
        click(at: gesture.location(in: view), button: KASTIO_BUTTON_PRIMARY)
    }

    @objc private func held(_ gesture: UILongPressGestureRecognizer) {
        guard streaming, gesture.state == .began else { return }
        click(at: gesture.location(in: view), button: KASTIO_BUTTON_SECONDARY)
    }

    @objc private func dragged(_ gesture: UIPanGestureRecognizer) {
        guard streaming else { return }
        let point = gesture.location(in: view)
        switch gesture.state {
        case .began:
            // The drag starts where the finger first landed, before it moved
            // far enough to count as a drag.
            let start = CGPoint(x: point.x - gesture.translation(in: view).x,
                                y: point.y - gesture.translation(in: view).y)
            // A drag that starts outside the picture does nothing.
            guard let (x, y) = position(start) else { return }
            dragging = true
            receiver.sendInput(kind: KASTIO_INPUT_MOVE, x: x, y: y)
            receiver.sendInput(kind: KASTIO_INPUT_PRESS, button: KASTIO_BUTTON_PRIMARY, x: x, y: y)
            if let (x, y) = position(point, clamp: true) {
                receiver.sendInput(kind: KASTIO_INPUT_MOVE, x: x, y: y)
            }
        case .changed:
            if dragging, let (x, y) = position(point, clamp: true) {
                receiver.sendInput(kind: KASTIO_INPUT_MOVE, x: x, y: y)
            }
        case .ended, .cancelled, .failed:
            guard dragging else { return }
            dragging = false
            if let (x, y) = position(point, clamp: true) {
                receiver.sendInput(kind: KASTIO_INPUT_RELEASE, button: KASTIO_BUTTON_PRIMARY,
                                   x: x, y: y)
            }
        default:
            break
        }
    }

    @objc private func scrolled(_ gesture: UIPanGestureRecognizer) {
        guard streaming else { return }
        let point = gesture.location(in: view)
        switch gesture.state {
        case .began:
            lastPan = gesture.translation(in: view)
        case .changed:
            let moved = gesture.translation(in: view)
            let rect = pictureRect
            guard rect.width > 0, let (x, y) = position(point, clamp: true) else { return }
            // Fingers moving up move the view down, as on a touch screen;
            // points become pixels of the picture.
            let toPixels = pictureSize.width / rect.width
            let dx = -(moved.x - lastPan.x) * toPixels
            let dy = -(moved.y - lastPan.y) * toPixels
            let clampPixels = { (v: CGFloat) in Int16(max(min(v.rounded(), 32767), -32768)) }
            let (sx, sy) = (clampPixels(dx), clampPixels(dy))
            // Movements under a pixel add up until they make one.
            if sx != 0 || sy != 0 {
                lastPan = moved
                receiver.sendInput(kind: KASTIO_INPUT_SCROLL, x: x, y: y, dx: sx, dy: sy)
            }
        default:
            break
        }
    }

    private func startListening() {
        state = -1
        listenError = receiver.listen(name: UIDevice.current.name,
                                      capabilitiesJSON: Self.capabilities)
        render()
    }

    /// Once a second: rates, the report to the source, the status line.
    private func tick() {
        let streaming = state == KASTIO_STATE_STREAMING
        let snapshot: (latency: UInt64, buffer: UInt64, text: String) = media.sync {
            let backlog = audio.backlogMicros
            let latency = targetDelayMicros + max(videoLateMicros, audioLateMicros) + backlog
            let offset = audioOffsetCount > 0 ? audioOffsetSum / audioOffsetCount / 1000 : 0
            let held = pictures > 0 ? heldSum / UInt64(pictures) / 1000 : 0
            let text = "\(pictures) fps · \(bytes * 8 / 1000) kbit/s · \(latency / 1000) ms"
                + " · \(skipped) skipped\narrive \(transitMaxMicros / 1000) ms · sound \(offset) ms"
                + " · held \(held) ms\nvideo: \(video.status)\naudio: \(audio.status)"
            pictures = 0
            bytes = 0
            transitMaxMicros = 0
            audioOffsetSum = 0
            audioOffsetCount = 0
            heldSum = 0
            return (latency, backlog + audio.prerollMicros, text)
        }
        if streaming {
            receiver.report(bufferMs: UInt32(min(snapshot.buffer / 1000, UInt64(UInt32.max))),
                            decodeMs: 0,
                            latencyMs: UInt32(min(snapshot.latency / 1000, UInt64(UInt32.max))))
        }
        line = snapshot.text
        render()
    }

    private func render() {
        let states = ["connected", "authenticating", "negotiating", "streaming", "closed"]
        let stateText = states.indices.contains(Int(state)) ? states[Int(state)] : "listening"
        waiting.isHidden = state == KASTIO_STATE_STREAMING
        var lines = ["\(stateText) · \(videoSize)", line]
        if let error = listenError { lines.append("listen 127.0.0.1:\(UsbProfile.port): \(error)") }
        if !lastError.isEmpty { lines.append("last error: \(lastError)") }
        status.text = lines.filter { !$0.isEmpty }.joined(separator: "\n")
    }

    // MARK: - ReceiverDelegate (library thread)

    func receiver(_ receiver: Receiver, didChangeState state: Int32) {
        DispatchQueue.main.async {
            self.state = state
            if state == KASTIO_STATE_CLOSED {
                self.media.async {
                    self.video.reset()
                    self.audio.stop()
                }
                // Listen again for the next cast.
                self.startListening()
            }
            self.render()
        }
    }

    func receiver(_ receiver: Receiver, didSelect json: String) {
        let select = (try? JSONSerialization.jsonObject(with: Data(json.utf8))) as? [String: Any]
        let tracks = select?["tracks"] as? [[String: Any]] ?? []
        let videoTrack = tracks.first { $0["kind"] as? String == "video" }
        let audioTrack = tracks.first { $0["kind"] as? String == "audio" }
        let rate = (audioTrack?["rate"] as? NSNumber)?.doubleValue ?? 48_000
        let channels = (audioTrack?["channels"] as? NSNumber)?.uint32Value ?? 2
        let delayMs = (select?["targetDelayMs"] as? NSNumber)?.uint64Value ?? 0
        // Decoders are set up before `ready`, as the spec asks.
        media.sync {
            video.reset()
            audio.configure(rate: rate, channels: channels)
            targetDelayMicros = delayMs * 1000
            lastVideoDeadline = DispatchTime(uptimeNanoseconds: 0)
            // A new cast, perhaps without sound, starts from no lateness.
            videoLateMicros = 0
            audioLateMicros = 0
        }
        if let id = (select?["selectId"] as? NSNumber)?.uint64Value {
            let status = receiver.ready(selectId: id)
            if status != KASTIO_OK {
                DispatchQueue.main.async { self.lastError = "ready refused (\(status.rawValue))" }
            }
        }
        let width = (videoTrack?["width"] as? NSNumber)?.doubleValue ?? 0
        let height = (videoTrack?["height"] as? NSNumber)?.doubleValue ?? 0
        let size = videoTrack.map { "\($0["width"] ?? "?")x\($0["height"] ?? "?")" } ?? "-"
        DispatchQueue.main.async {
            self.videoSize = size
            self.pictureSize = CGSize(width: width, height: height)
        }
    }

    func receiver(_ receiver: Receiver, didReceive frame: Frame) {
        media.async { self.schedule(frame) }
    }

    func receiver(_ receiver: Receiver, didFail code: Int32, message: String) {
        DispatchQueue.main.async { self.lastError = "\(code) \(message)" }
    }

    // MARK: - Timing (on `media`)

    private func schedule(_ frame: Frame) {
        bytes += frame.data.count
        if frame.isConfig {
            // AAC-LC needs nothing beyond the select's rate and channels.
            if frame.isVideo {
                video.configure(frame.data)
            }
            return
        }
        if frame.isVideo {
            scheduleVideo(frame)
        } else {
            scheduleAudio(frame)
        }
    }

    /// Audio is released at its render time, early by the queue's lead, so it
    /// is heard at that time.
    private func scheduleAudio(_ frame: Frame) {
        let lead = audio.leadMicros
        let release = frame.renderAtMicros > lead ? frame.renderAtMicros - lead : 0
        let now = monotonicMicros()
        let wait = release > now ? release - now : 0
        media.asyncAfter(deadline: .now() + .microseconds(Int(min(wait, Self.maxWaitMicros)))) {
            let done = monotonicMicros()
            self.audioLateMicros = release > 0 && done > release ? done - release : 0
            self.audio.enqueue(frame.data, pts: frame.ptsMicros, heardAt: frame.renderAtMicros)
        }
    }

    /// Video waits for the audio clock; without one yet, for its render time.
    private func scheduleVideo(_ frame: Frame) {
        var wait: UInt64 = 0
        var late: UInt64 = 0
        let arrived = monotonicMicros()
        if frame.renderAtMicros > 0 {
            // render_at is the capture time on this clock plus the target delay.
            let captured = Int64(frame.renderAtMicros) - Int64(targetDelayMicros)
            transitMaxMicros = max(transitMaxMicros, Int64(arrived) - captured)
        }
        var heard = audio.heardPts()
        if let clock = heard, frame.renderAtMicros > 0 {
            // The pts the sound should be at now, by the schedule.
            let due = Int64(frame.ptsMicros) - (Int64(frame.renderAtMicros) - Int64(arrived))
            let offset = Int64(clock) - due
            audioOffsetSum += offset
            audioOffsetCount += 1
            // The sound is released on the same schedule, so a clock far from it
            // is wrong; pictures then follow the schedule rather than wait.
            if abs(offset) > Self.clockTrustMicros {
                heard = nil
            }
        }
        if let heard = heard {
            if frame.ptsMicros > heard {
                wait = frame.ptsMicros - heard
            } else {
                late = heard - frame.ptsMicros
            }
        } else if frame.renderAtMicros > 0 {
            let now = monotonicMicros()
            if frame.renderAtMicros > now {
                wait = frame.renderAtMicros - now
            } else {
                late = now - frame.renderAtMicros
            }
        }
        if late > Self.skipLateMicros && !frame.isKey {
            skipped += 1
            return
        }
        // Late but not too late: shown at once. Deadlines never go backwards,
        // so a jump in the audio clock cannot reorder frames.
        let deadline = max(
            DispatchTime.now() + .microseconds(Int(min(wait, Self.maxWaitMicros))),
            lastVideoDeadline
        )
        heldSum += min(wait, Self.maxWaitMicros)
        lastVideoDeadline = deadline
        media.asyncAfter(deadline: deadline) {
            self.videoLateMicros = late
            self.video.enqueue(frame.data, key: frame.isKey)
            self.pictures += 1
        }
    }
}
