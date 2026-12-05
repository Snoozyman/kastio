// SPDX-License-Identifier: GPL-3.0-or-later

import AudioToolbox
import AVFoundation

/// Plays AAC-LC packets through an `AudioQueue`, which decodes them, and is
/// the master clock (spec: "Timing and A/V sync"): `heardPts` is the
/// timestamp of the sound leaving the device now.
///
/// Call only on one serial queue, except `queuedPackets` and `status`.
final class AudioPlayer {
    /// Packets queued before playback starts, so the queue never runs dry
    /// waiting for a packet that is released just in time.
    static let prerollPackets = 3
    /// The spec's rule: the buffer never settles above twice its target. A
    /// packet that would push it further is dropped.
    static let maxPackets = prerollPackets * 2

    private var queue: AudioQueueRef?
    /// Reports when the queue's clock skipped, as it does when it runs dry.
    private var timeline: AudioQueueTimelineRef?
    private var lostClock = false
    private var started = false
    private var rate = 48_000.0
    private var packetMicros: UInt64 = 21_333
    /// Set once per `configure`; reading `AVAudioSession` per packet is slow.
    private(set) var outputLatencyMicros: UInt64 = 0
    /// How far ahead of its render time a packet is enqueued: the output
    /// latency plus the preroll the queue holds.
    private(set) var leadMicros: UInt64 = 0

    /// Where the clock is anchored: the pts of a packet that started playing
    /// on an empty queue, and the queue's sample time at that moment. Packets
    /// after it play back to back until the queue runs dry again.
    private var anchorPts: UInt64 = 0
    private var anchorSample: Double = 0
    private var anchored = false

    private let lock = NSLock()
    private var queued = 0
    private var dropped = 0
    private var lastStatus = "-"

    init() {
        let session = AVAudioSession.sharedInstance()
        try? session.setCategory(.playback, mode: .moviePlayback, options: [])
        try? session.setActive(true)
    }

    /// Packets waiting in the queue; never negative.
    var queuedPackets: Int {
        lock.lock()
        defer { lock.unlock() }
        return max(0, queued)
    }

    /// The preroll, in microseconds.
    var prerollMicros: UInt64 { UInt64(Self.prerollPackets) * packetMicros }

    /// Audio buffered beyond the preroll, in microseconds.
    var backlogMicros: UInt64 {
        UInt64(max(0, queuedPackets - Self.prerollPackets)) * packetMicros
    }

    /// The last AudioQueue result worth showing, and packets dropped.
    var status: String {
        lock.lock()
        defer { lock.unlock() }
        return "\(lastStatus), \(max(0, queued)) queued, \(dropped) dropped"
    }

    /// Opens the queue for the `select`'s rate and channels.
    func configure(rate: Double, channels: UInt32) {
        stop()
        self.rate = rate
        packetMicros = UInt64(1024 / rate * 1_000_000)
        let session = AVAudioSession.sharedInstance()
        outputLatencyMicros = UInt64(max(0, session.outputLatency + session.ioBufferDuration) * 1_000_000)
        leadMicros = outputLatencyMicros + UInt64(Self.prerollPackets) * packetMicros
        var format = AudioStreamBasicDescription(
            mSampleRate: rate,
            mFormatID: kAudioFormatMPEG4AAC,
            mFormatFlags: 0,
            mBytesPerPacket: 0,
            mFramesPerPacket: 1024,
            mBytesPerFrame: 0,
            mChannelsPerFrame: channels,
            mBitsPerChannel: 0,
            mReserved: 0
        )
        let user = Unmanaged.passUnretained(self).toOpaque()
        var out: AudioQueueRef?
        let status = AudioQueueNewOutput(&format, { user, queue, buffer in
            AudioQueueFreeBuffer(queue, buffer)
            guard let user = user else { return }
            let player = Unmanaged<AudioPlayer>.fromOpaque(user).takeUnretainedValue()
            player.lock.lock()
            player.queued = max(0, player.queued - 1)
            player.lock.unlock()
        }, user, nil, nil, 0, &out)
        note(status == noErr ? "open" : "open failed \(status)")
        queue = status == noErr ? out : nil
        if let queue = queue {
            AudioQueueCreateTimeline(queue, &timeline)
        }
    }

    /// One raw AAC packet (no ADTS header) with its timestamp and the time,
    /// on the monotonic clock, it is to be heard.
    func enqueue(_ packet: [UInt8], pts: UInt64, heardAt: UInt64) {
        guard let queue = queue, !packet.isEmpty else { return }
        let backlog = queuedPackets
        if started && backlog >= Self.maxPackets {
            lock.lock()
            dropped += 1
            lock.unlock()
            return
        }
        var buffer: AudioQueueBufferRef?
        let allocated = AudioQueueAllocateBuffer(queue, UInt32(packet.count), &buffer)
        guard allocated == noErr, let buffer = buffer else {
            note("allocate failed \(allocated)")
            return
        }
        packet.withUnsafeBytes { raw in
            if let base = raw.baseAddress {
                buffer.pointee.mAudioData.copyMemory(from: base, byteCount: packet.count)
            }
        }
        buffer.pointee.mAudioDataByteSize = UInt32(packet.count)
        var description = AudioStreamPacketDescription(
            mStartOffset: 0, mVariableFramesInPacket: 0, mDataByteSize: UInt32(packet.count)
        )
        let enqueued = AudioQueueEnqueueBuffer(queue, buffer, 1, &description)
        guard enqueued == noErr else {
            AudioQueueFreeBuffer(queue, buffer)
            note("enqueue failed \(enqueued)")
            return
        }
        lock.lock()
        queued += 1
        lock.unlock()

        if !started {
            // The first packet is heard at its render time: the queue starts
            // then, holding what was released before it (the preroll). It
            // used to start once the preroll was queued, too early, and then
            // kept running dry.
            anchorPts = pts
            anchorSample = 0
            anchored = true
            let status: OSStatus
            if var start = hostTime(heardAt: heardAt) {
                status = AudioQueueStart(queue, &start)
            } else {
                status = AudioQueueStart(queue, nil)
            }
            started = status == noErr
            note(started ? "playing" : "start failed \(status)")
        } else if backlog == 0 || lostClock, let now = sampleTime() {
            // The queue ran dry, and its clock stood still meanwhile: what is
            // queued plays from now, this packet after it.
            let ahead = UInt64(backlog) * packetMicros
            anchorPts = pts > ahead ? pts - ahead : 0
            anchorSample = now
            lostClock = false
        }
    }

    /// The timestamp of the sound leaving the device now, or nil before
    /// playback starts.
    func heardPts() -> UInt64? {
        guard started, anchored, let now = sampleTime() else { return nil }
        let played = UInt64(max(0, now - anchorSample) / rate * 1_000_000)
        let at = anchorPts + played
        return at > outputLatencyMicros ? at - outputLatencyMicros : 0
    }

    func stop() {
        if let queue = queue {
            AudioQueueStop(queue, true)
            if let timeline = timeline {
                AudioQueueDisposeTimeline(queue, timeline)
            }
            AudioQueueDispose(queue, true)
        }
        queue = nil
        timeline = nil
        started = false
        anchored = false
        lostClock = false
        lock.lock()
        queued = 0
        lock.unlock()
    }

    deinit { stop() }

    private func sampleTime() -> Double? {
        guard let queue = queue else { return nil }
        var time = AudioTimeStamp()
        var skipped = DarwinBoolean(false)
        guard AudioQueueGetCurrentTime(queue, timeline, &time, &skipped) == noErr,
              time.mFlags.contains(.sampleTimeValid) else { return nil }
        if skipped.boolValue {
            lostClock = true
        }
        return time.mSampleTime
    }

    /// The host time to start the queue so a packet is heard at `heardAt`, or
    /// nil if that has passed.
    private func hostTime(heardAt: UInt64) -> AudioTimeStamp? {
        let target = heardAt > outputLatencyMicros ? heardAt - outputLatencyMicros : 0
        let now = monotonicMicros()
        guard target > now else { return nil }
        var info = mach_timebase_info_data_t()
        mach_timebase_info(&info)
        guard info.numer > 0 else { return nil }
        let ticks = (target - now) * 1000 * UInt64(info.denom) / UInt64(info.numer)
        var stamp = AudioTimeStamp()
        stamp.mHostTime = mach_absolute_time() + ticks
        stamp.mFlags = .hostTimeValid
        return stamp
    }

    private func note(_ text: String) {
        lock.lock()
        lastStatus = text
        lock.unlock()
    }
}
