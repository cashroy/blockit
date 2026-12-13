// Renders a plain test page of ordinary English text to a PNG, so the
// macOS CI runner can time Vision OCR without a screen or a checked-in image.
//   swift tools/mac/text-image.swift out.png [WIDTH HEIGHT]
import AppKit

let args = CommandLine.arguments
guard args.count >= 2 else {
    FileHandle.standardError.write("usage: text-image.swift OUT.png [W H]\n".data(using: .utf8)!)
    exit(2)
}
let w = args.count >= 4 ? Int(args[2]) ?? 1280 : 1280
let h = args.count >= 4 ? Int(args[3]) ?? 720 : 720
let lines = [
    "block it. OCR timing page",
    "The quick brown fox jumps over the lazy dog.",
    "Weather today: light rain in the morning, clearing by the afternoon.",
    "Meeting notes: review the budget, plan the next release, book the room.",
    "Recipe: two cups of flour, one egg, a pinch of salt and warm milk.",
    "Settings  Help  Account  Sign out  Search  Downloads  History",
    "Chapter 3. The train left the station a little after nine o'clock.",
    "Scores: home 21, away 17. Next game on Saturday at the main field.",
]
guard let rep = NSBitmapImageRep(
    bitmapDataPlanes: nil, pixelsWide: w, pixelsHigh: h, bitsPerSample: 8,
    samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
    colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0),
    let ctx = NSGraphicsContext(bitmapImageRep: rep)
else { exit(1) }
NSGraphicsContext.saveGraphicsState()
NSGraphicsContext.current = ctx
NSColor.white.setFill()
NSRect(x: 0, y: 0, width: w, height: h).fill()
let attrs: [NSAttributedString.Key: Any] = [
    .font: NSFont.systemFont(ofSize: 22),
    .foregroundColor: NSColor.black,
]
var y = CGFloat(h) - 60
for line in lines {
    (line as NSString).draw(at: NSPoint(x: 40, y: y), withAttributes: attrs)
    y -= 44
}
NSGraphicsContext.restoreGraphicsState()
guard let png = rep.representation(using: .png, properties: [:]) else { exit(1) }
try png.write(to: URL(fileURLWithPath: args[1]))
