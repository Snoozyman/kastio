// SPDX-License-Identifier: GPL-3.0-or-later

// iOS 12's libobjc predates objc_opt_self (added in iOS 13), but this
// toolchain's Swift object files still reference it. Returning the argument
// unchanged keeps ObjC class-receiver semantics.
@_cdecl("objc_opt_self")
public func objcOptSelfShim(_ object: UnsafeMutableRawPointer?) -> UnsafeMutableRawPointer? {
    object
}
