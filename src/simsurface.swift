// The simulator drawn by the terminal itself: `leaf sim open` in a terminal
// that shows Kitty graphics, such as the Herdr app, Ghostty or kitty, rather
// than in Rex.
//
// It works as the browser's terminal mode does (src/browser/surface.swift).
// The simulator's window, phone, bar and Ask card as in Rex, sits just past
// the edge of a display (`Offscreen.spot`), where the window server still
// draws it. leaf asks for the size it shows, sends the mouse and keys the
// terminal reports, and gets back the window's pixels, which it draws into
// the pane with Kitty graphics. Clicks reach the phone's own handlers, so a
// click on the glass touches the device and a drag beside it turns the
// phone, as in Rex.
//
// Protocol. stdin: one JSON object per line. Lines with `op` are input
// (`handle`); the rest are leaf's replies to the simulator's requests
// (`Simulator.replied`). stdout: framed messages (src/offscreen.swift).
//
// Environment: LEAF_SIM_SURFACE=terminal picks this mode; LEAF_PANE_DARK
// (1 dark, 0 light) follows the terminal's colors; LEAF_BROWSER_LOG (set:
// lines on stderr, which leaf adds to its log).

import AppKit

/// Lines for leaf's log, on stderr, when `LEAF_BROWSER_LOG` is set.
enum SimLog {
    static let on = !(ProcessInfo.processInfo.environment["LEAF_BROWSER_LOG"] ?? "").isEmpty
    static let started = Date()

    static func line(_ text: @autoclosure () -> String) {
        guard on else { return }
        let seconds = String(format: "%8.3f", Date().timeIntervalSince(started))
        FileHandle.standardError.write(Data("[helper \(seconds)] \(text())\n".utf8))
    }
}

final class SimSurface: NSObject {
    let simulator: Simulator
    let output = LeafOutput()
    var window: PaneWindow { simulator.window }
    /// Holds the simulator's views at the pane's size, inside a window one
    /// point wider (see `Offscreen.spot`).
    let container = NSView()

    /// The pane's size in pixels, the pixels per point, and its size in points.
    var pixels = CGSize(width: 1280, height: 800)
    var scale: CGFloat = 2
    var size = NSSize(width: 640, height: 400)

    /// Frames captured and not yet written; capture waits while it's `depth`.
    var inFlight = 0
    static let depth = 2
    let packing = DispatchQueue(label: "leaf.simsurface.packing", qos: .userInteractive)
    /// The last frame sent, so an unchanged one isn't sent again. Read and
    /// written on `packing`.
    var lastFrame: Data?
    var lastCapture = Date.distantPast
    var busyUntil = Date.distantPast
    var lastPress: (point: NSPoint, time: TimeInterval, count: Int)?
    /// Where `place` put the window, to notice macOS moving it.
    var placed = NSRect.zero
    /// Captures of another size than the frame, counted for the log. Read
    /// and written on `packing`.
    var unusual = 0
    /// Set once the pane is closing: no more frames go to leaf.
    var closing = false

    /// Frames while something moves: the phone turning, the device's
    /// screen changing, input.
    static let busyRate: TimeInterval = 1.0 / 60
    /// Frames while nothing has moved for `busyFor`: enough to catch a
    /// change the device makes on its own soon after.
    static let idleRate: TimeInterval = 1.0 / 8
    static let busyFor: TimeInterval = 1.5

    init(simulator: Simulator) {
        self.simulator = simulator
        super.init()
        simulator.terminalOutput = output
        let output = output
        simulator.closeInTerminal = { [weak self] in
            self?.closing = true
            // `close` quits once leaf has the message. Should leaf have
            // stopped reading, the write never ends; quit anyway.
            output.close()
            DispatchQueue.global().asyncAfter(deadline: .now() + 2) { exit(0) }
        }
    }

    func start() {
        window.contentView = container
        container.addSubview(simulator.root)
        place()
        window.orderFrontRegardless()
        listen()
        let timer = Timer(timeInterval: SimSurface.busyRate / 2, repeats: true) { [weak self] _ in self?.tick() }
        RunLoop.main.add(timer, forMode: .common)
        // Rex's refresh notices a device shut down elsewhere; here this does.
        // It also puts the window back if macOS moved it: when displays are
        // added, removed or rearranged, macOS keeps windows on them, and a
        // window pushed onto a display would show, or shrunk, lose its top
        // and with it the bar.
        Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { [weak self] _ in
            guard let self else { return }
            self.simulator.checkForShutdown()
            if self.window.frame != self.placed {
                SimLog.line("window moved to \(NSStringFromRect(self.window.frame)), not \(NSStringFromRect(self.placed)); placing it again")
                self.place()
            }
        }
        NotificationCenter.default.addObserver(forName: NSApplication.didChangeScreenParametersNotification,
                                               object: nil, queue: .main) { [weak self] _ in
            SimLog.line("displays changed: \(NSScreen.screens.map { NSStringFromRect($0.frame) })")
            self?.place()
        }
        SimLog.line("started; screens \(NSScreen.screens.map { NSStringFromRect($0.frame) }); window \(NSStringFromRect(window.frame))")
        busy()
    }

    func place() {
        let screens = NSScreen.screens.map { (frame: $0.frame, scale: $0.backingScaleFactor) }
        let frame = Offscreen.spot(for: size, on: screens, scale: scale)
            ?? NSRect(x: -32000, y: -32000, width: size.width + 1, height: size.height)
        window.setFrame(frame, display: true)
        placed = window.frame
        simulator.root.frame = NSRect(origin: .zero, size: size)
        busy()
    }

    // MARK: Input

    func listen() {
        var pending = Data()
        FileHandle.standardInput.readabilityHandler = { [weak self] handle in
            let chunk = handle.availableData
            if chunk.isEmpty {
                // leaf is gone, and with it the pane.
                handle.readabilityHandler = nil
                DispatchQueue.main.async { self?.simulator.shutDown() }
                return
            }
            pending.append(chunk)
            while let end = pending.firstIndex(of: UInt8(ascii: "\n")) {
                let line = Data(pending[pending.startIndex..<end])
                pending.removeSubrange(pending.startIndex...end)
                DispatchQueue.main.async { self?.received(line) }
            }
        }
    }

    func received(_ line: Data) {
        guard let object = (try? JSONSerialization.jsonObject(with: line)) as? [String: Any] else { return }
        if object["op"] != nil {
            handle(object)
        } else {
            simulator.replied(line)
        }
    }

    func handle(_ request: [String: Any]) {
        let number = { (key: String) -> CGFloat in CGFloat((request[key] as? NSNumber)?.doubleValue ?? 0) }
        switch request["op"] as? String {
        case "resize": resize(width: number("width"), height: number("height"), scale: number("scale"))
        case "mouse": mouse(request)
        case "scroll":
            scroll(x: number("x"), y: number("y"), dx: number("dx"), dy: number("dy"),
                   mods: Offscreen.modifiers(request["mods"]))
        case "key":
            key(request["key"] as? String ?? "", text: request["text"] as? String ?? "",
                mods: Offscreen.modifiers(request["mods"]))
        case "text": paste(request["text"] as? String ?? "")
        default: return
        }
        simulator.lastInputAt = Date()
        busy()
    }

    func resize(width: CGFloat, height: CGFloat, scale: CGFloat) {
        guard width >= 1, height >= 1 else { return }
        self.scale = scale > 0 ? scale : 1
        pixels = CGSize(width: width.rounded(), height: height.rounded())
        size = NSSize(width: (width / self.scale).rounded(), height: (height / self.scale).rounded())
        place()
        packing.async { self.lastFrame = nil }
    }

    /// A point leaf reports, in pixels from the pane's top left, in the window.
    func point(x: CGFloat, y: CGFloat) -> NSPoint {
        NSPoint(x: x / scale, y: size.height - y / scale)
    }

    func mouse(_ request: [String: Any]) {
        let point = point(x: CGFloat((request["x"] as? NSNumber)?.doubleValue ?? 0),
                          y: CGFloat((request["y"] as? NSNumber)?.doubleValue ?? 0))
        let flags = Offscreen.modifiers(request["mods"])
        let button = request["button"] as? String ?? "left"
        let action = request["action"] as? String ?? "move"
        // The phone takes no hovering.
        guard action != "move" else { return }
        let now = ProcessInfo.processInfo.systemUptime
        var clicks = 1
        let type: NSEvent.EventType
        switch (action, button) {
        case ("down", "right"): type = .rightMouseDown
        case ("down", _): type = .leftMouseDown
        case ("up", "right"): type = .rightMouseUp
        case ("up", _): type = .leftMouseUp
        case ("drag", "right"): type = .rightMouseDragged
        default: type = .leftMouseDragged
        }
        if action == "down" {
            if let last = lastPress, now - last.time < NSEvent.doubleClickInterval,
               abs(last.point.x - point.x) < 5, abs(last.point.y - point.y) < 5 {
                clicks = last.count + 1
            }
            lastPress = (point, now, clicks)
        } else if let last = lastPress {
            clicks = last.count
        }
        guard let event = NSEvent.mouseEvent(with: type, location: point, modifierFlags: flags, timestamp: now,
                                             windowNumber: window.windowNumber, context: nil, eventNumber: 0,
                                             clickCount: clicks, pressure: action == "up" ? 0 : 1) else { return }
        // Through the app's queue: a button tracks a press in a loop that
        // reads it, and would never see a release sent any other way.
        NSApp.postEvent(event, atStart: false)
    }

    /// Wheel events turn the phone. They can only be made through Core
    /// Graphics, and AppKit reads their screen position as the position in
    /// the window they're sent to.
    func scroll(x: CGFloat, y: CGFloat, dx: CGFloat, dy: CGFloat, mods: NSEvent.ModifierFlags) {
        let point = point(x: x, y: y)
        guard let cg = CGEvent(scrollWheelEvent2Source: nil, units: .pixel, wheelCount: 2,
                               wheel1: Int32((-dy / scale).rounded()), wheel2: Int32((-dx / scale).rounded()),
                               wheel3: 0) else { return }
        let top = NSScreen.screens.first?.frame.height ?? 0
        cg.location = CGPoint(x: point.x, y: top - point.y)
        cg.setIntegerValueField(.scrollWheelEventIsContinuous, value: 1)
        guard let event = NSEvent(cgEvent: cg) else { return }
        window.sendEvent(event)
    }

    /// Whether typing goes to the device, rather than to the Ask card's field.
    var typingToPhone: Bool { !(window.firstResponder is NSTextView) }

    func key(_ name: String, text: String, mods: NSEvent.ModifierFlags) {
        // Text typed on the phone goes in whole, as a paste does: the HID
        // keyboard presses shift itself where a character needs it.
        if typingToPhone, name.isEmpty, !text.isEmpty, mods.isDisjoint(with: [.command, .control, .option]) {
            simulator.typeText(text)
            return
        }
        guard let (down, up) = Offscreen.keyEvents(name: name, text: text, mods: mods,
                                                   windowNumber: window.windowNumber) else { return }
        // The simulator's shortcuts (⌘⇧H, ⌘L, ⌘0, ⌘W) are menu items. The app
        // is never active, so AppKit won't offer them itself.
        if mods.contains(.command), NSApp.mainMenu?.performKeyEquivalent(with: down) == true { return }
        window.sendEvent(down)
        window.sendEvent(up)
    }

    func paste(_ text: String) {
        guard !text.isEmpty else { return }
        if typingToPhone {
            simulator.typeText(text)
        } else if let editor = window.firstResponder as? NSTextView {
            editor.insertText(text, replacementRange: editor.selectedRange())
        }
    }

    // MARK: Frames

    func busy() {
        busyUntil = Date().addingTimeInterval(SimSurface.busyFor)
    }

    func tick() {
        let now = Date()
        let rate = now < busyUntil ? SimSurface.busyRate : SimSurface.idleRate
        guard !closing, inFlight < SimSurface.depth, now.timeIntervalSince(lastCapture) >= rate * 0.9 else { return }
        capture()
    }

    func capture() {
        lastCapture = Date()
        window.displayIfNeeded()
        let (size, pixels) = (self.size, self.pixels)
        guard window.frame.width > 1,
              let image = CGWindowListCreateImage(.null, .optionIncludingWindow, CGWindowID(window.windowNumber),
                                                  [.bestResolution, .boundsIgnoreFraming]) else { return }
        inFlight += 1
        let content = size.width / window.frame.width
        packing.async {
            let (width, height) = (Int(pixels.width), Int(pixels.height))
            switch Offscreen.packed(image, content: content, width: width, height: height) {
            case .frame(let body): self.send(body)
            case .unusual(let picture):
                self.unusual += 1
                if self.unusual <= 3 || self.unusual % 100 == 0 {
                    SimLog.line("capture \(self.unusual) was \(picture.width)x\(picture.height) for \(width)x\(height); redrawn")
                }
                if let body = SimSurface.drawn(picture, width: width, height: height) { self.send(body) } else { self.done() }
            case .blank: self.done()
            }
        }
    }

    /// A picture of another size drawn into a frame's body. Runs on `packing`.
    static func drawn(_ picture: CGImage, width: Int, height: Int) -> Data? {
        guard width > 0, height > 0, let space = CGColorSpace(name: CGColorSpace.sRGB) else { return nil }
        var body = Data(count: 8 + width * height * 4)
        let drawn = body.withUnsafeMutableBytes { buffer -> Bool in
            guard let start = buffer.baseAddress else { return false }
            start.storeBytes(of: UInt32(width).littleEndian, as: UInt32.self)
            start.storeBytes(of: UInt32(height).littleEndian, toByteOffset: 4, as: UInt32.self)
            let info = CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue
            guard let context = CGContext(data: start + 8, width: width, height: height, bitsPerComponent: 8,
                                          bytesPerRow: width * 4, space: space, bitmapInfo: info) else { return false }
            context.interpolationQuality = .high
            context.draw(picture, in: CGRect(x: 0, y: 0, width: width, height: height))
            return true
        }
        return drawn ? body : nil
    }

    /// Sends a frame's body unless it's the one sent last. Runs on `packing`.
    func send(_ body: Data) {
        guard body != lastFrame else { return done() }
        lastFrame = body
        // A changed frame keeps the busy rate, so the phone turning or the
        // device's screen animating plays at full speed.
        DispatchQueue.main.async { self.busy() }
        output.send(kind: UInt8(ascii: "F"), body) { self.done() }
    }

    func done() {
        DispatchQueue.main.async { self.inFlight -= 1 }
    }
}
