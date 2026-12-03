// SPDX-License-Identifier: GPL-3.0-or-later

// kastio-capture: captures the main display and the system sound with
// ScreenCaptureKit and writes them to stdout for `kastio cast` (macOS 13+).
//
// Usage: kastio-capture <max-width> <max-height> <fps>
//
// The picture is scaled on the GPU to fit max-width x max-height, keeping
// the display's shape and never upscaling. Messages on stdout are
// [kind: u8][length: u32 LE][payload]:
//
//   'S'  u32 width, u32 height: the picture size, once, before any frame
//   'V'  u32 width, u32 height, then width * height * 4 bytes of BGRA rows
//   'A'  f32 LE samples, interleaved stereo at 48 kHz
//   'E'  UTF-8 message; the helper then exits with status 1
//
// The helper exits when stdin closes, so it never outlives `kastio`.

import CoreMedia
import CoreVideo
import Darwin
import Foundation
import ScreenCaptureKit

let sampleRate = 48_000
let channels = 2

/// Serialises writes from the video and audio queues.
let writeLock = NSLock()

func writeAll(_ bytes: UnsafeRawBufferPointer) -> Bool {
    var offset = 0
    while offset < bytes.count {
        let n = Darwin.write(1, bytes.baseAddress! + offset, bytes.count - offset)
        if n < 0 {
            if errno == EINTR { continue }
            return false
        }
        offset += n
    }
    return true
}

/// Sends one message; `kastio` has gone if it cannot, so the helper ends.
func send(_ kind: Character, _ payload: Data) {
    var header = Data([kind.asciiValue!])
    var length = UInt32(payload.count).littleEndian
    header.append(Data(bytes: &length, count: 4))
    writeLock.lock()
    let ok = header.withUnsafeBytes(writeAll) && payload.withUnsafeBytes(writeAll)
    writeLock.unlock()
    if !ok { exit(0) }
}

func u32(_ value: Int) -> Data {
    var v = UInt32(value).littleEndian
    return Data(bytes: &v, count: 4)
}

func fail(_ message: String) -> Never {
    send("E", Data(message.utf8))
    exit(1)
}

/// The largest even size with the shape of `width` x `height` that fits the bounds.
func fit(_ width: Int, _ height: Int, _ maxWidth: Int, _ maxHeight: Int) -> (Int, Int) {
    let scale = min(1.0, Double(maxWidth) / Double(width), Double(maxHeight) / Double(height))
    let even = { (v: Double) in max(2, Int(v) & ~1) }
    return (even(Double(width) * scale), even(Double(height) * scale))
}

final class Output: NSObject, SCStreamOutput, SCStreamDelegate {
    func stream(_ stream: SCStream, didOutputSampleBuffer sample: CMSampleBuffer, of type: SCStreamOutputType) {
        guard sample.isValid else { return }
        switch type {
        case .screen: video(sample)
        case .audio: audio(sample)
        default: break
        }
    }

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        fail("capture stopped: \(error.localizedDescription)")
    }

    private func video(_ sample: CMSampleBuffer) {
        // Frames without new content (idle, blank) carry no picture.
        guard let attachments = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: false)
            as? [[SCStreamFrameInfo: Any]],
            let raw = attachments.first?[.status] as? Int,
            SCFrameStatus(rawValue: raw) == .complete,
            let pixels = sample.imageBuffer
        else { return }
        CVPixelBufferLockBaseAddress(pixels, .readOnly)
        defer { CVPixelBufferUnlockBaseAddress(pixels, .readOnly) }
        guard let base = CVPixelBufferGetBaseAddress(pixels) else { return }
        let width = CVPixelBufferGetWidth(pixels)
        let height = CVPixelBufferGetHeight(pixels)
        let stride = CVPixelBufferGetBytesPerRow(pixels)
        let row = width * 4
        var payload = u32(width) + u32(height)
        payload.reserveCapacity(8 + row * height)
        for y in 0..<height {
            payload.append(base.advanced(by: y * stride).assumingMemoryBound(to: UInt8.self), count: row)
        }
        send("V", payload)
    }

    private func audio(_ sample: CMSampleBuffer) {
        guard let format = sample.formatDescription?.audioStreamBasicDescription,
              format.mFormatFlags & kAudioFormatFlagIsFloat != 0,
              format.mBitsPerChannel == 32
        else { return }
        let interleaved = format.mFormatFlags & kAudioFormatFlagIsNonInterleaved == 0
        try? sample.withAudioBufferList { list, _ in
            var payload = Data()
            if interleaved {
                for buffer in list {
                    guard let data = buffer.mData else { continue }
                    payload.append(data.assumingMemoryBound(to: UInt8.self), count: Int(buffer.mDataByteSize))
                }
            } else {
                // One buffer per channel: interleave them (mono is doubled).
                let planes = list.compactMap { buffer -> UnsafeBufferPointer<Float>? in
                    guard let data = buffer.mData else { return nil }
                    let count = Int(buffer.mDataByteSize) / 4
                    return UnsafeBufferPointer(start: data.assumingMemoryBound(to: Float.self), count: count)
                }
                guard let first = planes.first else { return }
                var samples = [Float]()
                samples.reserveCapacity(first.count * channels)
                for i in 0..<first.count {
                    for c in 0..<channels {
                        let plane = planes[min(c, planes.count - 1)]
                        samples.append(i < plane.count ? plane[i] : 0)
                    }
                }
                samples.withUnsafeBytes { payload.append(contentsOf: $0) }
            }
            if !payload.isEmpty { send("A", payload) }
        }
    }
}

let arguments = CommandLine.arguments.dropFirst().compactMap { Int($0) }
guard arguments.count == 3, arguments.allSatisfy({ $0 > 0 }) else {
    FileHandle.standardError.write(Data("usage: kastio-capture <max-width> <max-height> <fps>\n".utf8))
    exit(2)
}
let (maxWidth, maxHeight, fps) = (arguments[0], arguments[1], arguments[2])

signal(SIGPIPE, SIG_IGN)
// Ends with kastio: its end of stdin closes when it exits.
Thread.detachNewThread {
    var byte: UInt8 = 0
    while Darwin.read(0, &byte, 1) > 0 {}
    exit(0)
}

let output = Output()
var running: SCStream?

Task {
    let content: SCShareableContent
    do {
        content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
    } catch {
        fail("no screen recording permission (System Settings → Privacy & Security → Screen & System Audio Recording): \(error.localizedDescription)")
    }
    let main = CGMainDisplayID()
    guard let display = content.displays.first(where: { $0.displayID == main }) ?? content.displays.first else {
        fail("no display to capture")
    }
    let mode = CGDisplayCopyDisplayMode(display.displayID)
    let pixelWidth = mode?.pixelWidth ?? display.width
    let pixelHeight = mode?.pixelHeight ?? display.height
    let (width, height) = fit(pixelWidth, pixelHeight, maxWidth, maxHeight)

    let config = SCStreamConfiguration()
    config.width = width
    config.height = height
    config.pixelFormat = kCVPixelFormatType_32BGRA
    config.minimumFrameInterval = CMTime(value: 1, timescale: CMTimeScale(fps))
    config.queueDepth = 3
    config.showsCursor = true
    config.capturesAudio = true
    config.sampleRate = sampleRate
    config.channelCount = channels
    config.excludesCurrentProcessAudio = true

    let filter = SCContentFilter(display: display, excludingWindows: [])
    let stream = SCStream(filter: filter, configuration: config, delegate: output)
    do {
        try stream.addStreamOutput(output, type: .screen, sampleHandlerQueue: DispatchQueue(label: "kastio.video"))
        try stream.addStreamOutput(output, type: .audio, sampleHandlerQueue: DispatchQueue(label: "kastio.audio"))
        send("S", u32(width) + u32(height))
        try await stream.startCapture()
    } catch {
        fail("cannot start capture: \(error.localizedDescription)")
    }
    running = stream
}

dispatchMain()
