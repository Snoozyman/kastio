// SPDX-License-Identifier: GPL-3.0-or-later

import AVFoundation
import CoreMedia
import UIKit

/// Hands H.264 to an `AVSampleBufferDisplayLayer`, which decodes it in
/// hardware. Each frame is enqueued at its render time and shown at once.
/// Call only on one serial queue.
final class VideoRenderer {
    let layer = AVSampleBufferDisplayLayer()
    private var format: CMVideoFormatDescription?
    private var waitingForKey = true
    private var formatStatus = "no config"

    /// The format description and the layer, for the status line.
    var status: String {
        var text = formatStatus
        if layer.status == .failed {
            text += ", layer failed: \(layer.error?.localizedDescription ?? "?")"
        }
        return text
    }

    init() {
        layer.videoGravity = .resizeAspect
        layer.backgroundColor = UIColor.black.cgColor
    }

    /// A CONFIG frame: SPS and PPS in Annex B.
    func configure(_ data: [UInt8]) {
        let units = AnnexB.units(data)
        guard let sps = units.first(where: { AnnexB.type($0) == 7 }).map(Array.init),
              let pps = units.first(where: { AnnexB.type($0) == 8 }).map(Array.init)
        else { return }
        var out: CMFormatDescription?
        let status = sps.withUnsafeBufferPointer { s in
            pps.withUnsafeBufferPointer { p -> OSStatus in
                guard let sp = s.baseAddress, let pp = p.baseAddress else { return -1 }
                let pointers = [sp, pp]
                let sizes = [sps.count, pps.count]
                return CMVideoFormatDescriptionCreateFromH264ParameterSets(
                    allocator: kCFAllocatorDefault,
                    parameterSetCount: 2,
                    parameterSetPointers: pointers,
                    parameterSetSizes: sizes,
                    nalUnitHeaderLength: 4,
                    formatDescriptionOut: &out
                )
            }
        }
        if status == noErr, let out = out {
            format = out
            waitingForKey = true
            let size = CMVideoFormatDescriptionGetDimensions(out)
            formatStatus = "h264 \(size.width)x\(size.height)"
        } else {
            formatStatus = "format failed \(status)"
        }
    }

    /// Returns false if the layer failed and was reset; the next keyframe
    /// starts it again.
    @discardableResult
    func enqueue(_ data: [UInt8], key: Bool) -> Bool {
        if layer.status == .failed {
            layer.flush()
            waitingForKey = true
        }
        guard let format = format else { return true }
        if waitingForKey && !key { return true }
        waitingForKey = false
        let avcc = AnnexB.avcc(AnnexB.units(data))
        guard !avcc.isEmpty, let sample = Self.sample(avcc, format: format) else { return true }
        layer.enqueue(sample)
        return layer.status != .failed
    }

    func reset() {
        layer.flushAndRemoveImage()
        format = nil
        waitingForKey = true
        formatStatus = "no config"
    }

    private static func sample(_ bytes: [UInt8], format: CMVideoFormatDescription) -> CMSampleBuffer? {
        var block: CMBlockBuffer?
        guard CMBlockBufferCreateWithMemoryBlock(
            allocator: kCFAllocatorDefault, memoryBlock: nil, blockLength: bytes.count,
            blockAllocator: kCFAllocatorDefault, customBlockSource: nil, offsetToData: 0,
            dataLength: bytes.count, flags: 0, blockBufferOut: &block
        ) == noErr, let block = block else { return nil }
        let copied = bytes.withUnsafeBytes { raw -> OSStatus in
            guard let base = raw.baseAddress else { return -1 }
            return CMBlockBufferReplaceDataBytes(
                with: base, blockBuffer: block, offsetIntoDestination: 0, dataLength: bytes.count
            )
        }
        guard copied == noErr else { return nil }
        var sample: CMSampleBuffer?
        var size = bytes.count
        guard CMSampleBufferCreateReady(
            allocator: kCFAllocatorDefault, dataBuffer: block, formatDescription: format,
            sampleCount: 1, sampleTimingEntryCount: 0, sampleTimingArray: nil,
            sampleSizeEntryCount: 1, sampleSizeArray: &size, sampleBufferOut: &sample
        ) == noErr, let sample = sample else { return nil }
        if let attachments = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: true),
           CFArrayGetCount(attachments) > 0 {
            let dict = unsafeBitCast(CFArrayGetValueAtIndex(attachments, 0), to: CFMutableDictionary.self)
            CFDictionarySetValue(
                dict,
                Unmanaged.passUnretained(kCMSampleAttachmentKey_DisplayImmediately).toOpaque(),
                Unmanaged.passUnretained(kCFBooleanTrue).toOpaque()
            )
        }
        return sample
    }
}
