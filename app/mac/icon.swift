// Draws the icon: swift mac/icon.swift out.png
import AppKit
let image = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: 1024, pixelsHigh: 1024, bitsPerSample: 8,
    samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: image)
func color(_ hex: Int) -> NSColor {
    NSColor(deviceRed: Double(hex >> 16) / 255, green: Double(hex >> 8 & 255) / 255, blue: Double(hex & 255) / 255, alpha: 1)
}
// Apple's grid leaves a margin of 100 around the shape.
let plate = NSBezierPath(roundedRect: NSRect(x: 100, y: 100, width: 824, height: 824), xRadius: 185, yRadius: 185)
NSGradient(starting: color(0x34343C), ending: color(0x18181B))!.draw(in: plate, angle: -90)
// A hub, and the agents around it. One of them needs you.
let center = NSPoint(x: 512, y: 512)
func dot(_ p: NSPoint, _ r: Double, _ c: Int) {
    color(c).setFill()
    NSBezierPath(ovalIn: NSRect(x: p.x - r, y: p.y - r, width: 2 * r, height: 2 * r)).fill()
}
let agents: [(Double, Int)] = [(90, 0xFFAB66), (210, 0x7DB0FF), (330, 0x7DB0FF)]
let places = agents.map { (a, c) in
    (NSPoint(x: center.x + 235 * cos(a * .pi / 180), y: center.y + 235 * sin(a * .pi / 180)), c)
}
for (p, _) in places {
    let line = NSBezierPath()
    line.move(to: center)
    line.line(to: p)
    line.lineWidth = 34
    color(0x6B6B78).setStroke()
    line.stroke()
}
for (p, c) in places { dot(p, 78, c) }
dot(center, 104, 0xEFEFF2)
try! image.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: CommandLine.arguments[1]))
