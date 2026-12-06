// SPDX-License-Identifier: GPL-3.0-or-later

import CKastio
import Foundation

/// The USB profile (spec: "USB profile"): public values, trusted because only
/// a computer paired through usbmuxd can reach a loopback listener.
enum UsbProfile {
    /// SHA-256 of `cast-usb-v1 token`.
    static let token: [UInt8] = [
        0x13, 0x2a, 0x29, 0x1b, 0x68, 0x1e, 0xcc, 0xee, 0xff, 0xa7, 0xef, 0xff, 0xc2, 0x50,
        0xb2, 0x26, 0x3e, 0x7e, 0xbb, 0xc2, 0x73, 0xa8, 0x60, 0xf3, 0x3a, 0x64, 0x3c, 0x00,
        0x18, 0xea, 0x9e, 0x98,
    ]
    /// The first 16 bytes of SHA-256 of `cast-usb-v1 session`, as hex.
    static let session = "2f354077a3405dda5ee6c33579ae5417"
    /// The port the app listens on; the computer runs `iproxy 47001:47001`.
    static let port: UInt16 = 47001
}

/// One frame from the source, copied out of the library's buffer.
struct Frame {
    let type: UInt8
    let flags: UInt8
    let track: UInt8
    let data: [UInt8]
    /// When to present it, on `CLOCK_MONOTONIC`; 0 until the clock offset is
    /// known.
    let renderAtMicros: UInt64
    /// Presentation time on the source's media clock.
    let ptsMicros: UInt64

    var isVideo: Bool { type == UInt8(KASTIO_TYPE_VIDEO) }
    var isKey: Bool { flags & UInt8(KASTIO_FLAG_KEY) != 0 }
    var isConfig: Bool { flags & UInt8(KASTIO_FLAG_CONFIG) != 0 }
}

protocol ReceiverDelegate: AnyObject {
    func receiver(_ receiver: Receiver, didChangeState state: Int32)
    func receiver(_ receiver: Receiver, didSelect json: String)
    func receiver(_ receiver: Receiver, didReceive frame: Frame)
    func receiver(_ receiver: Receiver, didFail code: Int32, message: String)
}

/// One listening sink session at a time, on the Rust core's C ABI.
/// Callbacks arrive on the library's thread.
final class Receiver {
    weak var delegate: ReceiverDelegate?
    private var session: OpaquePointer?

    static var abiVersion: UInt32 { kastio_abi_version() }

    /// Starts listening on loopback with the USB profile.
    func listen(name: String, capabilitiesJSON: String) -> String? {
        stop()
        var callbacks = kastio_callbacks()
        callbacks.struct_size = UInt32(MemoryLayout<kastio_callbacks>.size)
        callbacks.user_data = Unmanaged.passUnretained(self).toOpaque()
        callbacks.on_state = { user, state in
            Receiver.from(user).map { $0.delegate?.receiver($0, didChangeState: state) }
        }
        callbacks.on_select = { user, json in
            guard let r = Receiver.from(user), let json = json else { return }
            r.delegate?.receiver(r, didSelect: String(cString: json))
        }
        callbacks.on_frame = { user, frame, renderAt in
            guard let r = Receiver.from(user), let f = frame?.pointee else { return }
            let data = f.data.map { Array(UnsafeBufferPointer(start: $0, count: f.len)) } ?? []
            r.delegate?.receiver(r, didReceive: Frame(
                type: f.type, flags: f.flags, track: f.track, data: data, renderAtMicros: renderAt,
                ptsMicros: f.pts_us
            ))
        }
        callbacks.on_error = { user, code, message in
            guard let r = Receiver.from(user) else { return }
            let text = message.map { String(cString: $0) } ?? ""
            r.delegate?.receiver(r, didFail: code, message: text)
        }

        var out: OpaquePointer?
        let status: kastio_status = name.withCString { cName in
            capabilitiesJSON.withCString { cCaps in
                UsbProfile.session.withCString { cSession in
                    UsbProfile.token.withUnsafeBufferPointer { token in
                        var config = kastio_config()
                        config.struct_size = UInt32(MemoryLayout<kastio_config>.size)
                        config.device_name = cName
                        config.capabilities_json = cCaps
                        config.token = token.baseAddress
                        config.session_id = cSession
                        config.listen_port = UsbProfile.port
                        return kastio_sink_listen(&config, &callbacks, true, &out)
                    }
                }
            }
        }
        guard status == KASTIO_OK else {
            return String(cString: kastio_last_error())
        }
        session = out
        return nil
    }

    /// Returns the status of `kastio_sink_ready`.
    func ready(selectId: UInt64) -> kastio_status {
        guard let session = session else { return KASTIO_ERR_STATE }
        return kastio_sink_ready(session, selectId)
    }

    /// Sends one pointer event (spec: "Input back-channel"); `x` and `y` run
    /// from 0 to 65535 across the picture. Refused, and nothing is sent,
    /// unless streaming to a computer that takes input.
    @discardableResult
    func sendInput(kind: Int32, button: Int32 = 0, x: UInt16, y: UInt16,
                   dx: Int16 = 0, dy: Int16 = 0) -> kastio_status {
        guard let session = session else { return KASTIO_ERR_STATE }
        return kastio_send_input(session, UInt8(kind), UInt8(button), x, y, dx, dy)
    }

    /// The numbers the next `stats` message carries to the source.
    func report(bufferMs: UInt32, decodeMs: UInt32, latencyMs: UInt32) {
        guard let session = session else { return }
        _ = kastio_sink_report(session, bufferMs, decodeMs, latencyMs)
    }

    func stop() {
        guard let session = session else { return }
        kastio_free(session)
        self.session = nil
    }

    deinit { stop() }

    private static func from(_ user: UnsafeMutableRawPointer?) -> Receiver? {
        guard let user = user else { return nil }
        return Unmanaged<Receiver>.fromOpaque(user).takeUnretainedValue()
    }
}
