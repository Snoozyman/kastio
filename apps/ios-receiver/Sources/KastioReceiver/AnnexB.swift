// SPDX-License-Identifier: GPL-3.0-or-later

import Foundation

/// H.264 Annex B helpers: frames arrive with start codes (spec: "Codecs"),
/// VideoToolbox wants each NAL unit behind a 4-byte big-endian length.
enum AnnexB {
    /// The NAL units in `data`, without their start codes.
    static func units(_ data: [UInt8]) -> [ArraySlice<UInt8>] {
        var starts: [(code: Int, payload: Int)] = []
        var i = 0
        while i + 3 <= data.count {
            if data[i] == 0, data[i + 1] == 0 {
                if data[i + 2] == 1 {
                    starts.append((i, i + 3))
                    i += 3
                    continue
                }
                if i + 4 <= data.count, data[i + 2] == 0, data[i + 3] == 1 {
                    starts.append((i, i + 4))
                    i += 4
                    continue
                }
            }
            i += 1
        }
        var units: [ArraySlice<UInt8>] = []
        for (n, start) in starts.enumerated() {
            let end = n + 1 < starts.count ? starts[n + 1].code : data.count
            if start.payload < end {
                units.append(data[start.payload..<end])
            }
        }
        return units
    }

    static func type(_ unit: ArraySlice<UInt8>) -> UInt8 {
        unit.first.map { $0 & 0x1f } ?? 0
    }

    /// The units with a 4-byte length each, leaving out parameter sets and
    /// access unit delimiters, which the format description already holds.
    static func avcc(_ units: [ArraySlice<UInt8>]) -> [UInt8] {
        var out: [UInt8] = []
        for unit in units where ![7, 8, 9].contains(type(unit)) {
            let n = UInt32(unit.count)
            out += [UInt8(n >> 24), UInt8(n >> 16 & 0xff), UInt8(n >> 8 & 0xff), UInt8(n & 0xff)]
            out += unit
        }
        return out
    }
}
