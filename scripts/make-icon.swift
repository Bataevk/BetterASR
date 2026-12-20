// Draws the app icon (a microphone on a rounded gradient square) into assets/AppIcon.icns.
// Run: swift scripts/make-icon.swift   (needs iconutil, part of macOS)
import AppKit

func draw(size: CGFloat) -> NSBitmapImageRep {
    let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: Int(size), pixelsHigh: Int(size),
                               bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
                               colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
    NSGraphicsContext.saveGraphicsState()
    NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
    let s = size / 1024
    // macOS icon grid: 824 pt square with ~185 pt corner radius, centred in 1024
    let tile = NSBezierPath(roundedRect: NSRect(x: 100 * s, y: 100 * s, width: 824 * s, height: 824 * s),
                            xRadius: 185 * s, yRadius: 185 * s)
    NSGradient(colors: [NSColor(srgbRed: 0.16, green: 0.42, blue: 0.98, alpha: 1),
                        NSColor(srgbRed: 0.42, green: 0.20, blue: 0.86, alpha: 1)])!
        .draw(in: tile, angle: -90)
    NSColor.white.setFill()
    NSColor.white.setStroke()
    // capsule
    NSBezierPath(roundedRect: NSRect(x: 412 * s, y: 430 * s, width: 200 * s, height: 330 * s),
                 xRadius: 100 * s, yRadius: 100 * s).fill()
    // holder: a U around the lower half of the capsule
    let holder = NSBezierPath()
    holder.lineWidth = 44 * s
    holder.lineCapStyle = .round
    holder.appendArc(withCenter: NSPoint(x: 512 * s, y: 540 * s), radius: 160 * s, startAngle: 180, endAngle: 0,
                     clockwise: false)
    holder.stroke()
    // stem and base
    let stem = NSBezierPath()
    stem.lineWidth = 44 * s
    stem.lineCapStyle = .round
    stem.move(to: NSPoint(x: 512 * s, y: 380 * s))
    stem.line(to: NSPoint(x: 512 * s, y: 300 * s))
    stem.move(to: NSPoint(x: 422 * s, y: 290 * s))
    stem.line(to: NSPoint(x: 602 * s, y: 290 * s))
    stem.stroke()
    NSGraphicsContext.restoreGraphicsState()
    return rep
}

let root = URL(fileURLWithPath: CommandLine.arguments[0]).deletingLastPathComponent().deletingLastPathComponent()
let set = root.appendingPathComponent("assets/AppIcon.iconset")
try? FileManager.default.removeItem(at: set)
try FileManager.default.createDirectory(at: set, withIntermediateDirectories: true)
for base in [16, 32, 128, 256, 512] {
    for scale in [1, 2] {
        let name = scale == 1 ? "icon_\(base)x\(base).png" : "icon_\(base)x\(base)@2x.png"
        let png = draw(size: CGFloat(base * scale)).representation(using: .png, properties: [:])!
        try png.write(to: set.appendingPathComponent(name))
    }
}
let p = Process()
p.executableURL = URL(fileURLWithPath: "/usr/bin/iconutil")
p.arguments = ["-c", "icns", set.path, "-o", root.appendingPathComponent("assets/AppIcon.icns").path]
try p.run()
p.waitUntilExit()
try? FileManager.default.removeItem(at: set)
print("assets/AppIcon.icns")
