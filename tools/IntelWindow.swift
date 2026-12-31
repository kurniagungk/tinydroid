import AppKit
import AVFoundation
import Metal
import QuartzCore

private let metalShaderSource = """
#include <metal_stdlib>
using namespace metal;
struct Uniforms { float4 rect; };
struct VOut { float4 pos [[position]]; float2 uv; };
vertex VOut vs(uint id [[vertex_id]], constant Uniforms &u [[buffer(0)]]) {
    float2 p = float2(id & 1, id >> 1);
    VOut o;
    o.pos = float4(mix(u.rect.xy, u.rect.zw, p), 0.0, 1.0);
    o.uv = float2(p.x, 1.0 - p.y);
    return o;
}
fragment float4 fs(VOut in [[stage_in]], texture2d<float> tex [[texture(0)]]) {
    constexpr sampler s(mag_filter::linear, min_filter::linear, address::clamp_to_edge);
    return float4(tex.sample(s, in.uv).rgb, 1.0);
}
"""
private struct DrawUniforms {
    var rect: SIMD4<Float>
}

final class Screen: NSView, NSWindowDelegate {
    var socket: URLSessionWebSocketTask?
    var bitmap: NSBitmapImageRep?
    var frameWidth = 0
    var frameHeight = 0
    var useMetal = false
    var metalLayer: CAMetalLayer?
    var metalDevice: MTLDevice?
    var metalQueue: MTLCommandQueue?
    var metalPipeline: MTLRenderPipelineState?
    var metalTextures: [MTLTexture] = []
    var metalSlot = 0
    var readers: [MTLCommandBuffer?] = [nil, nil]
    var currentTexture: MTLTexture?
    let shared: UnsafeMutableRawPointer? = {
        guard let path = ProcessInfo.processInfo.environment["TINYDROID_FRAME"] else { return nil }
        let fd = Darwin.open(path, O_RDONLY | O_NOFOLLOW)
        guard fd >= 0 else { return nil }
        defer { close(fd) }
        var info = stat()
        guard fstat(fd,&info) == 0, info.st_uid == geteuid(), info.st_mode & 0o077 == 0,
              info.st_mode & S_IFMT == S_IFREG, info.st_size == 16 << 20 else { return nil }
        let ptr = mmap(nil,16 << 20,PROT_READ,MAP_SHARED,fd,0)
        return ptr == MAP_FAILED ? nil : ptr
    }()
    deinit { if let shared { munmap(shared,16 << 20) } }
    var sharedFrames = 0
    lazy var audio = AVAudioEngine()
    lazy var player = AVAudioPlayerNode()
    let format = AVAudioFormat(standardFormatWithSampleRate: 48000, channels: 2)!
    var queued = 0
    override var acceptsFirstResponder: Bool { true }
    override var isFlipped: Bool { true }
    func setupMetal() {
        guard let dev = MTLCreateSystemDefaultDevice(),
              let queue = dev.makeCommandQueue(),
              let lib = try? dev.makeLibrary(source: metalShaderSource, options: nil),
              let vs = lib.makeFunction(name: "vs"),
              let fs = lib.makeFunction(name: "fs") else { return }
        let desc = MTLRenderPipelineDescriptor()
        desc.vertexFunction = vs
        desc.fragmentFunction = fs
        desc.colorAttachments[0].pixelFormat = .bgra8Unorm
        guard let pipe = try? dev.makeRenderPipelineState(descriptor: desc) else { return }
        let ml = CAMetalLayer()
        ml.device = dev
        ml.pixelFormat = .bgra8Unorm
        ml.framebufferOnly = true
        ml.isOpaque = true
        ml.displaySyncEnabled = false
        ml.contentsScale = window?.backingScaleFactor ?? NSScreen.main?.backingScaleFactor ?? 1.0
        wantsLayer = true
        layer = ml
        metalDevice = dev
        metalQueue = queue
        metalPipeline = pipe
        metalLayer = ml
        useMetal = true
    }
    func ensureTextures(_ w: Int, _ h: Int) -> Bool {
        guard let dev = metalDevice else { return false }
        if let t = metalTextures.first, t.width == w, t.height == h { return true }
        let desc = MTLTextureDescriptor.texture2DDescriptor(pixelFormat: .rgba8Unorm, width: w, height: h, mipmapped: false)
        desc.usage = [.shaderRead]
        desc.storageMode = .managed
        guard let t0 = dev.makeTexture(descriptor: desc), let t1 = dev.makeTexture(descriptor: desc) else { return false }
        metalTextures = [t0, t1]
        metalSlot = 0
        return true
    }
    func renderMetal() {
        let tex = currentTexture ?? (metalTextures.isEmpty ? nil : metalTextures[metalSlot])
        guard useMetal, let ml = metalLayer, let queue = metalQueue, let pipe = metalPipeline,
              let tex, bounds.width > 0, bounds.height > 0 else { return }
        let scale = window?.backingScaleFactor ?? 1.0
        ml.contentsScale = scale
        let dw = max(1, Int((bounds.width * scale).rounded()))
        let dh = max(1, Int((bounds.height * scale).rounded()))
        if Int(ml.drawableSize.width) != dw || Int(ml.drawableSize.height) != dh {
            ml.drawableSize = CGSize(width: dw, height: dh)
        }
        guard let drawable = ml.nextDrawable(), let cmd = queue.makeCommandBuffer() else { return }
        let pass = MTLRenderPassDescriptor()
        pass.colorAttachments[0].texture = drawable.texture
        pass.colorAttachments[0].loadAction = .clear
        pass.colorAttachments[0].storeAction = .store
        pass.colorAttachments[0].clearColor = MTLClearColorMake(0, 0, 0, 1)
        guard let enc = cmd.makeRenderCommandEncoder(descriptor: pass) else { return }
        let a = area
        let x0 = Float(a.minX / bounds.width) * 2.0 - 1.0
        let x1 = Float(a.maxX / bounds.width) * 2.0 - 1.0
        // Metal clip space Y is up; NSView is flipped (Y down).
        let y0 = 1.0 - Float(a.maxY / bounds.height) * 2.0
        let y1 = 1.0 - Float(a.minY / bounds.height) * 2.0
        var u = DrawUniforms(rect: SIMD4<Float>(x0, y0, x1, y1))
        enc.setRenderPipelineState(pipe)
        enc.setVertexBytes(&u, length: MemoryLayout<DrawUniforms>.stride, index: 0)
        enc.setFragmentTexture(tex, index: 0)
        enc.drawPrimitives(type: .triangleStrip, vertexStart: 0, vertexCount: 4)
        enc.endEncoding()
        cmd.present(drawable)
        readers[metalSlot] = cmd
        cmd.commit()
    }
    var area: NSRect {
        let fw = frameWidth > 0 ? CGFloat(frameWidth) : (bitmap?.size.width ?? 0)
        let fh = frameHeight > 0 ? CGFloat(frameHeight) : (bitmap?.size.height ?? 0)
        guard fw > 0, fh > 0 else { return .zero }
        let scale = min(bounds.width/fw, bounds.height/fh)
        let w = fw*scale, h = fh*scale
        return NSRect(x:(bounds.width-w)/2,y:(bounds.height-h)/2,width:w,height:h)
    }
    override func layout() {
        super.layout()
        if useMetal { renderMetal() }
    }
    override func draw(_ rect: NSRect) {
        if useMetal { renderMetal(); return }
        NSColor.black.setFill()
        rect.fill()
        bitmap?.draw(in: area, from: .zero, operation: .copy, fraction: 1, respectFlipped: true, hints: nil)
    }
    func send(_ text: String) {
        socket?.send(.string(text)) { error in
            if let error { NSLog("Send failed: %@",error.localizedDescription) }
            else if text.hasPrefix("t 0 ") || text.hasPrefix("t 1 ") { NSLog("Touch %d",text.hasPrefix("t 0 ") ? 0 : 1) }
        }
    }
    func connect() {
        var r = URLRequest(url: URL(string:"ws://127.0.0.1:8080/ws")!)
        r.setValue("http://127.0.0.1:8080", forHTTPHeaderField:"Origin")
        if shared != nil { r.setValue("1",forHTTPHeaderField:"X-TinyDroid-Frame") }
        let s = URLSession.shared.webSocketTask(with:r)
        s.maximumMessageSize = 32 << 20
        socket = s
        s.resume()
        receive(s)
        if audio.isRunning { send("sound") }
    }
    func receive(_ s: URLSessionWebSocketTask) {
        s.receive { result in DispatchQueue.main.async {
            guard s === self.socket else { return }
            switch result {
            case .failure(let e):
                NSLog("%@",e.localizedDescription)
                self.window?.title = "TinyDroid · Terputus — ⌘R untuk menyambung"
                self.socket = nil
                return
            case .success(.data(let d)):
                if d.count >= 4 && d[0] == 0 && d[1] == 0 { self.sound(d) }
                else if self.frameData(d) {
                    self.send("ok")
                    if self.useMetal { self.renderMetal() } else { self.needsDisplay = true }
                }
                else { NSLog("Invalid frame"); s.cancel(); return }
            default: break
            }
            self.receive(s)
        }}
    }
    func sound(_ d: Data) {
        let n = (d.count-4)/4
        guard n > 0, n <= 48000, queued < 9600, let b = AVAudioPCMBuffer(pcmFormat:format, frameCapacity:UInt32(n)) else { return }
        b.frameLength = UInt32(n)
        d.withUnsafeBytes { raw in
            let p = raw.bindMemory(to:Int16.self)
            for ch in 0...1 {
                let dest = b.floatChannelData![ch]
                for i in 0..<n { dest[i] = Float(p[2+i*2+ch])/32768 }
            }
        }
        queued += n
        player.scheduleBuffer(b) { DispatchQueue.main.async { self.queued -= n } }
    }
    func frameData(_ d: Data) -> Bool {
        guard d.count >= 12, d.count%4 == 0 else { return false }
        return d.withUnsafeBytes { raw in
            let h = raw.bindMemory(to:UInt16.self)
            let w = Int(h[0]), height = Int(h[1]), x = Int(h[2]), y = Int(h[3]), width = Int(h[4]), rows = Int(h[5])
            guard w > 0, height > 0, w*height <= 16777216, x+width <= w, y+rows <= height else { return false }
            let resized = frameWidth != w || frameHeight != height
            if resized {
                frameWidth = w; frameHeight = height
                window?.title = "TinyDroid · Intel   \(w) × \(height)"
                NSLog("Frame %dx%d",w,height)
            }
            if d.count == 12 {
                guard let shared, w*height <= 4194304, width > 0, rows > 0 else { return false }
                if useMetal && ensureTextures(w, height) {
                    let fullFrame = x == 0 && y == 0 && width == w && rows == height
                    if fullFrame { metalSlot = (metalSlot + 1) & 1 }
                    readers[metalSlot]?.waitUntilCompleted()
                    let tex = metalTextures[metalSlot]
                    let region = MTLRegionMake2D(x, y, width, rows)
                    let offset = (y * w + x) * 4
                    tex.replace(region: region, mipmapLevel: 0, withBytes: shared + offset, bytesPerRow: w * 4)
                    currentTexture = tex
                    sharedFrames += 1
                    if sharedFrames == 1 { NSLog("AppKit: shared frame received") }
                    return true
                }
            }
            if bitmap?.pixelsWide != w || bitmap?.pixelsHigh != height {
                bitmap = NSBitmapImageRep(bitmapDataPlanes:nil,pixelsWide:w,pixelsHigh:height,bitsPerSample:8,samplesPerPixel:4,hasAlpha:true,isPlanar:false,colorSpaceName:.deviceRGB,bytesPerRow:w*4,bitsPerPixel:32)
                guard let pixels = bitmap?.bitmapData else { return false }
                memset(pixels,0,w*height*4)
            }
            guard let pixels = bitmap?.bitmapData else { return false }
            if d.count == 12 {
                guard let shared, w*height <= 4194304, width > 0, rows > 0 else { return false }
                if x == 0 && width == w {
                    let offset = y * w * 4
                    memcpy(pixels + offset, shared + offset, rows * w * 4)
                } else {
                    for row in y..<(y+rows) {
                        let offset = (row*w+x)*4
                        memcpy(pixels+offset, shared+offset, width*4)
                    }
                }
                sharedFrames += 1
                if sharedFrames == 1 { NSLog("AppKit: shared frame received") }
                return true
            }
            let src = raw.bindMemory(to:UInt32.self)
            var i = 3
            for row in y..<(y+rows) {
                var col = x
                while col < x+width {
                    guard i < src.count else { return false }
                    let k = src[i]; i += 1
                    let literal = k & 0x80000000 != 0
                    let count = literal ? Int(k & 65535) : Int(k)
                    let words = literal ? count : 1
                    guard count > 0, col+count <= x+width, i+words <= src.count else { return false }
                    let dest = pixels.advanced(by:4*(row*w+col))
                    if literal { memcpy(dest,src.baseAddress!+i,4*count) }
                    else { memset_pattern4(dest,src.baseAddress!+i,4*count) }
                    col += count; i += words
                }
            }
            guard i == src.count else { return false }
            if useMetal && ensureTextures(w, height) {
                readers[metalSlot]?.waitUntilCompleted()
                let tex = metalTextures[metalSlot]
                let region = MTLRegionMake2D(x, y, width, rows)
                let offset = (y * w + x) * 4
                tex.replace(region: region, mipmapLevel: 0, withBytes: pixels + offset, bytesPerRow: w * 4)
                currentTexture = tex
            }
            return true
        }
    }
    func point(_ event: NSEvent) -> String? {
        let fw = frameWidth > 0 ? frameWidth : (bitmap?.pixelsWide ?? 0)
        let fh = frameHeight > 0 ? frameHeight : (bitmap?.pixelsHigh ?? 0)
        guard fw > 0, fh > 0, area.width > 0 else { return nil }
        let p = convert(event.locationInWindow,from:nil)
        let x = max(0,min(fw-1,Int((p.x-area.minX)*CGFloat(fw)/area.width)))
        let y = max(0,min(fh-1,Int((p.y-area.minY)*CGFloat(fh)/area.height)))
        return "\(x) \(y)"
    }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
    override func rightMouseDown(with event: NSEvent) { tap(4) }
    var pressed = false
    var release: String?
    func finishTouch() {
        if let p = release { send("t 1 "+p); release = nil }
    }
    var gesture = 0
    var downAt = 0.0
    override func mouseDown(with e: NSEvent) {
        if area.contains(convert(e.locationInWindow,from:nil)), let p = point(e) { finishTouch(); gesture += 1; pressed = true; downAt = ProcessInfo.processInfo.systemUptime; send("t 0 "+p) }
    }
    override func mouseDragged(with e: NSEvent) { if pressed, let p = point(e) { send("t 2 "+p) } }
    override func mouseUp(with e: NSEvent) {
        guard pressed, let p = point(e) else { return }
        pressed = false
        release = p
        // Keep a quick click down until the game can sample it on another frame.
        let id = gesture
        let delay = max(0,0.24 - (ProcessInfo.processInfo.systemUptime - downAt))
        if delay > 0.10 {
            DispatchQueue.main.asyncAfter(deadline:.now()+0.10) {
                if self.gesture == id, self.release != nil { self.send("t 2 "+p) }
            }
        }
        DispatchQueue.main.asyncAfter(deadline:.now()+delay) { if self.gesture == id { self.finishTouch() } }
    }
    override func scrollWheel(with e: NSEvent) {
        let scale: CGFloat = e.hasPreciseScrollingDeltas ? 1.4 : 46
        if let p = point(e) { send("w \(p) \(scale*e.scrollingDeltaX) \(scale*e.scrollingDeltaY) 0") }
    }
    @objc func key(_ sender: NSMenuItem) { tap(sender.tag) }
    func tap(_ k: Int) { send("k 0 \(k) 0"); send("k 1 \(k) 0") }
    @objc func turnScreen() { send("turn") }
    @objc func reconnect() { socket?.cancel(); bitmap = nil; currentTexture = nil; connect() }
    override func keyDown(with e: NSEvent) {
        if let k = [53:4,36:66,51:67,48:61,123:21,124:22,125:20,126:19][Int(e.keyCode)] { tap(k) }
        else if !e.modifierFlags.contains(.command), let text = e.characters { send("x "+text) }
    }
    func windowWillClose(_ notification: Notification) { socket?.cancel(); NSApp.terminate(nil) }
}
let app = NSApplication.shared
let screen = Screen()
if CommandLine.arguments.contains("--test") {
    func packet(_ words:[UInt32]) -> Data { words.withUnsafeBytes { Data($0) } }
    precondition(screen.frameData(packet([0x10003,0,0x10003,2,0xff0000ff,0x80000001,0xff112233])))
    precondition(screen.bitmap!.bitmapData![8] == 0x33)
    precondition(!screen.frameData(packet([0x10003,0,0x10003,4,0])))
    precondition(!screen.frameData(packet([0x10003,0,0x10003,0x80000003])))
    screen.frame = NSRect(x:0,y:0,width:600,height:400)
    precondition(screen.area == NSRect(x:0,y:100,width:600,height:200))
    precondition(screen.frameData(packet([0x20002,0,0x20002,0x80000002,1,2,0x80000002,3,4])))
    precondition(screen.bitmap!.bitmapData![12] == 4)
    precondition(screen.frameData(packet([0x20002,0x10001,0x10001,0x80000001,9])))
    precondition(screen.bitmap!.bitmapData![12] == 9 && screen.bitmap!.bitmapData![8] == 3)
    print("Frame tests OK"); exit(0)
}
app.setActivationPolicy(.regular)
let window = NSWindow(contentRect:NSRect(x:0,y:0,width:820,height:480),styleMask:[.titled,.closable,.miniaturizable,.resizable],backing:.buffered,defer:false)
window.title = "TinyDroid · Menghubungkan…"
window.contentView = screen
window.delegate = screen
window.center()
window.makeKeyAndOrderFront(nil)
window.makeFirstResponder(screen)
screen.setupMetal()
let menu = NSMenu()
let commands = NSMenu()
let root = NSMenuItem()
menu.addItem(root)
root.submenu = commands
for (title,shortcut,action,code) in [("Kembali","[",#selector(Screen.key(_:)),4),("Beranda","1",#selector(Screen.key(_:)),3),("Putar layar","t",#selector(Screen.turnScreen),0),("Sambungkan ulang","r",#selector(Screen.reconnect),0),("Keluar","q",#selector(NSApplication.terminate(_:)),0)] {
    let item = commands.addItem(withTitle:title,action:action,keyEquivalent:shortcut)
    item.target = shortcut == "q" ? app : screen
    item.tag = code
}
app.mainMenu = menu
screen.audio.attach(screen.player)
screen.audio.connect(screen.player,to:screen.audio.mainMixerNode,format:screen.format)
do { try screen.audio.start(); screen.player.play() } catch { NSLog("Audio: %@",error.localizedDescription) }
screen.connect()
app.activate(ignoringOtherApps:true)
app.run()
