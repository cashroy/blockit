// Draws the installer's corner mark: the "block it." wordmark
// (ink on light, white on dark; the period in red). Run from this folder:
//   swift art.swift      → resources/background.png, background-dark.png
// The PNGs are committed; rerun only to change the mark.
import AppKit

func draw(_ name: String, text: NSColor) {
    let size = NSSize(width: 190, height: 70) // points; drawn at 2x
    let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: Int(size.width * 2),
        pixelsHigh: Int(size.height * 2), bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true,
        isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
    rep.size = size
    NSGraphicsContext.saveGraphicsState()
    NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
    let red = NSColor(srgbRed: 0xe1 / 255, green: 0x06 / 255, blue: 0, alpha: 1)
    let font = NSFont.systemFont(ofSize: 26, weight: .black)
    let s = NSMutableAttributedString(string: "block it.", attributes: [.font: font, .foregroundColor: text, .kern: -0.6])
    s.addAttribute(.foregroundColor, value: red, range: NSRange(location: 8, length: 1))
    s.draw(at: NSPoint(x: 22, y: 20))
    NSGraphicsContext.restoreGraphicsState()
    try! rep.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: "resources/\(name)"))
}
draw("background.png", text: NSColor(srgbRed: 0x0b / 255, green: 0x0b / 255, blue: 0x0b / 255, alpha: 1))
draw("background-dark.png", text: .white)
