// Shared by leaf's helpers that draw in the terminal (the browser in
// src/browser/surface.swift, the simulator in src/simsurface.swift): a
// window kept just past the edge of a display, which the window server
// still draws, its picture packed into frames, and the framed messages that
// carry those frames and JSON to leaf on stdout.
//
// stdout carries messages of one kind byte, a 4-byte little-endian length,
// and the body. `J`: a JSON request or event for leaf. `F`: a frame, its
// width and height as little-endian u32s, then BGRA pixels, row by row from
// the top. leaf reads them in src/browserview.rs.

import AppKit

/// What goes to leaf, framed, from one queue so messages never interleave.
final class LeafOutput {
    let queue = DispatchQueue(label: "leaf.surface.output")

    /// Queues a message; `written` runs on the queue once it's out.
    func send(kind: UInt8, _ body: Data, written: (() -> Void)? = nil) {
        var header = Data([kind])
        var length = UInt32(body.count).littleEndian
        header.append(Data(bytes: &length, count: 4))
        queue.async {
            do {
                // Keep frame-sized payloads out of a second concatenated
                // allocation. At Retina terminal sizes that temporary can
                // be tens of megabytes per capture.
                try FileHandle.standardOutput.write(contentsOf: header)
                try FileHandle.standardOutput.write(contentsOf: body)
            } catch {
                // leaf is gone, and with it the pane.
                exit(0)
            }
            written?()
        }
    }

    /// Sends one JSON object; false when it can't be encoded.
    func tell(_ object: [String: Any]) -> Bool {
        guard let data = try? JSONSerialization.data(withJSONObject: object) else { return false }
        send(kind: UInt8(ascii: "J"), data)
        return true
    }

    /// Tells leaf the person closed the browser, then quits once that's out.
    func close() {
        _ = tell(["closed": [String: Any]()])
        queue.async { exit(0) }
    }
}

enum Offscreen {
    /// Where `place` puts a window of `size`: past the left edge of a
    /// display, where only its last column of points, which the page leaves
    /// empty, touches the display, and the rest touches no display. Displays
    /// with at least `scale` pixels per point come first, then the leftmost.
    /// Along the edge the window lines up with the display's bottom, or
    /// hangs below or above it, whichever clears the other displays.
    static func spot(for size: NSSize, on screens: [(frame: NSRect, scale: CGFloat)], scale: CGFloat) -> NSRect? {
        let order = screens.enumerated().sorted { a, b in
            let (sharpA, sharpB) = (a.element.scale >= scale, b.element.scale >= scale)
            if sharpA != sharpB { return sharpA }
            if a.element.frame.minX != b.element.frame.minX { return a.element.frame.minX < b.element.frame.minX }
            return a.offset < b.offset
        }
        for (index, screen) in order {
            let s = screen.frame
            let others = screens.enumerated().filter { $0.offset != index }.map(\.element.frame)
            for y in [s.minY, s.minY - size.height + 1, s.maxY - 1] {
                let spot = NSRect(x: s.minX - size.width, y: y, width: size.width + 1, height: size.height)
                if !others.contains(where: { $0.intersects(spot) }) { return spot }
            }
        }
        return nil
    }

    /// What the window server's picture makes.
    enum Packed {
        /// A frame's body, ready to send.
        case frame(Data)
        /// Fully transparent, as the window server's picture is of a window
        /// it isn't drawing. The browser's own background is opaque.
        case blank
        /// Not the size or layout a frame can be copied from, so it's drawn
        /// instead: the browser's part of the window, without the clear column.
        case unusual(CGImage)
    }

    /// Reads the window server's picture once, straight from its buffer:
    /// checks it isn't blank, and copies the browser's part of each row
    /// into a frame body (the size, then BGRA rows). One pass and one copy,
    /// with no drawing, so no time spent converting colors.
    static func packed(_ image: CGImage, content: CGFloat, width: Int, height: Int) -> Packed {
        let shown = Int((CGFloat(image.width) * content).rounded())
        guard shown > 0, let data = image.dataProvider?.data, let base = CFDataGetBytePtr(data) else { return .blank }
        let length = CFDataGetLength(data)
        let stride = image.bytesPerRow
        let row = shown * 4
        guard image.height > 0, (image.height - 1) * stride + row <= length else { return .blank }
        // A few dozen pixels spread over the picture tell a blank one.
        let samples = 64
        let blank = (0..<samples).allSatisfy { n in
            let y = n * image.height / samples, x = (n * 7919) % shown
            let at = y * stride + x * 4
            return base[at] == 0 && base[at + 3] == 0
        }
        if blank { return .blank }
        let info = image.bitmapInfo
        // The page is laid out in whole points, so at 2x a pane an odd
        // number of pixels across or down comes out a pixel larger than
        // asked. That pixel is cut off, not scaled away: scaling would blur
        // every frame and redraw it, which is several times slower.
        guard image.bitsPerPixel == 32, image.bitsPerComponent == 8, info.contains(.byteOrder32Little),
              [.premultipliedFirst, .noneSkipFirst, .first].contains(image.alphaInfo),
              (width...width + 1).contains(shown), (height...height + 1).contains(image.height) else {
            let cropped = image.cropping(to: CGRect(x: 0, y: 0, width: shown, height: image.height))
            return cropped.map(Packed.unusual) ?? .blank
        }
        let out = width * 4
        var body = Data(count: 8 + out * height)
        body.withUnsafeMutableBytes { buffer in
            guard let start = buffer.baseAddress else { return }
            start.storeBytes(of: UInt32(width).littleEndian, as: UInt32.self)
            start.storeBytes(of: UInt32(height).littleEndian, toByteOffset: 4, as: UInt32.self)
            if stride == out {
                memcpy(start + 8, base, out * height)
            } else {
                for y in 0..<height {
                    memcpy(start + 8 + y * out, base + y * stride, out)
                }
            }
        }
        return .frame(body)
    }

    static let named: [String: (code: UInt16, character: Int)] = [
        "enter": (36, 0x0D), "tab": (48, 0x09), "backspace": (51, 0x7F), "esc": (53, 0x1B),
        "left": (123, NSLeftArrowFunctionKey), "right": (124, NSRightArrowFunctionKey),
        "down": (125, NSDownArrowFunctionKey), "up": (126, NSUpArrowFunctionKey),
        "home": (115, NSHomeFunctionKey), "end": (119, NSEndFunctionKey),
        "pageup": (116, NSPageUpFunctionKey), "pagedown": (121, NSPageDownFunctionKey),
        "delete": (117, NSDeleteFunctionKey), "insert": (114, NSHelpFunctionKey),
        "f1": (122, NSF1FunctionKey), "f2": (120, NSF2FunctionKey), "f3": (99, NSF3FunctionKey),
        "f4": (118, NSF4FunctionKey), "f5": (96, NSF5FunctionKey), "f6": (97, NSF6FunctionKey),
        "f7": (98, NSF7FunctionKey), "f8": (100, NSF8FunctionKey), "f9": (101, NSF9FunctionKey),
        "f10": (109, NSF10FunctionKey), "f11": (103, NSF11FunctionKey), "f12": (111, NSF12FunctionKey),
    ]

    /// US layout key codes for typed characters, so shortcuts that read the
    /// key code (⌘A, ⌃A) find the key.
    static let letterCodes: [Character: UInt16] = [
        "a": 0, "s": 1, "d": 2, "f": 3, "h": 4, "g": 5, "z": 6, "x": 7, "c": 8, "v": 9, "b": 11, "q": 12,
        "w": 13, "e": 14, "r": 15, "y": 16, "t": 17, "1": 18, "2": 19, "3": 20, "4": 21, "6": 22, "5": 23,
        "=": 24, "9": 25, "7": 26, "-": 27, "8": 28, "0": 29, "]": 30, "o": 31, "u": 32, "[": 33, "i": 34,
        "p": 35, "l": 37, "j": 38, "'": 39, "k": 40, ";": 41, "\\": 42, ",": 43, "/": 44, "n": 45, "m": 46,
        ".": 47, "`": 50, " ": 49,
    ]

    /// A key press and release from leaf's `key` op: `name` for a key
    /// that types nothing (`enter`, `left`), else `text`, what it types.
    static func keyEvents(name: String, text: String, mods: NSEvent.ModifierFlags,
                          windowNumber: Int) -> (NSEvent, NSEvent)? {
        var flags = mods
        let code: UInt16
        let characters: String
        let unmodified: String
        if let key = named[name], let scalar = UnicodeScalar(key.character) {
            code = key.code
            characters = String(Character(scalar))
            unmodified = characters
            if key.character >= 0xF700 { flags.insert(.function) }
            if (123...126).contains(key.code) { flags.insert(.numericPad) }
        } else if let first = text.first {
            let lower = Character(first.lowercased())
            code = letterCodes[lower] ?? 0
            unmodified = String(lower)
            if mods.contains(.control), let ascii = lower.asciiValue, (97...122).contains(ascii) {
                characters = String(Character(UnicodeScalar(ascii - 96)))
            } else {
                characters = text
            }
        } else {
            return nil
        }
        let now = ProcessInfo.processInfo.systemUptime
        guard let down = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: flags, timestamp: now,
                                          windowNumber: windowNumber, context: nil, characters: characters,
                                          charactersIgnoringModifiers: unmodified, isARepeat: false, keyCode: code),
              let up = NSEvent.keyEvent(with: .keyUp, location: .zero, modifierFlags: flags, timestamp: now,
                                        windowNumber: windowNumber, context: nil, characters: characters,
                                        charactersIgnoringModifiers: unmodified, isARepeat: false, keyCode: code)
        else { return nil }
        return (down, up)
    }

    /// The modifiers leaf names in an op's `mods`.
    static func modifiers(_ value: Any?) -> NSEvent.ModifierFlags {
        var flags: NSEvent.ModifierFlags = []
        for name in value as? [String] ?? [] {
            switch name {
            case "shift": flags.insert(.shift)
            case "ctrl": flags.insert(.control)
            case "alt": flags.insert(.option)
            case "cmd": flags.insert(.command)
            default: break
            }
        }
        return flags
    }
}
