import AppKit
import CoreImage

let srgb = CGColorSpace(name: CGColorSpace.sRGB)!
let ci = CIContext(options: [.workingColorSpace: NSNull()])
let square = CGRect(x: 0, y: 0, width: 1024, height: 1024)
func canvas(_ paint: (CGContext) -> Void) -> CGImage {
    let c = CGContext(
        data: nil, width: 1024, height: 1024, bitsPerComponent: 8, bytesPerRow: 4096, space: srgb,
        bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
    c.translateBy(x: 0, y: 1024)
    c.scaleBy(x: 1, y: -1)
    paint(c)
    return c.makeImage()!
}
func save(_ name: String, _ paint: (CGContext) -> Void) throws {
    let bitmap = NSBitmapImageRep(cgImage: canvas(paint))
    try bitmap.representation(using: .png, properties: [:])!.write(
        to: URL(fileURLWithPath: name + ".png"))
}
func color(_ n: Int, _ a: CGFloat = 1) -> CGColor {
    CGColor(
        srgbRed: CGFloat(n >> 16) / 255, green: CGFloat((n >> 8) & 255) / 255,
        blue: CGFloat(n & 255) / 255, alpha: a)
}
func glow(
    _ c: CGContext, _ x: CGFloat, _ y: CGFloat, _ w: CGFloat, _ h: CGFloat, _ rgb: Int,
    _ a: CGFloat = 1
) {
    let g = CGGradient(
        colorsSpace: srgb, colors: [color(rgb, a), color(rgb, a * 0.64), color(rgb, 0)] as CFArray,
        locations: [0, 0.42, 1])!
    c.saveGState()
    c.translateBy(x: x, y: y)
    c.scaleBy(x: w, y: h)
    c.drawRadialGradient(
        g, startCenter: .zero, startRadius: 0, endCenter: .zero, endRadius: 1, options: [])
    c.restoreGState()
}
func fade(_ c: CGContext, _ colors: [Int], _ p: CGPoint, _ q: CGPoint) {
    let g = CGGradient(
        colorsSpace: srgb, colors: colors.map { color($0) } as CFArray, locations: nil)!
    c.drawLinearGradient(
        g, start: p, end: q, options: [.drawsAfterEndLocation, .drawsBeforeStartLocation])
}
func fill(_ c: CGContext, _ path: CGPath, _ n: Int, _ a: CGFloat = 1) {
    c.addPath(path)
    c.setFillColor(color(n, a))
    c.fillPath()
}
func clip(_ c: CGContext, _ path: CGPath, _ body: () -> Void) {
    c.saveGState()
    c.addPath(path)
    c.clip()
    body()
    c.restoreGState()
}
func blur(
    _ c: CGContext, _ path: CGPath, _ rgb: Int, _ r: CGFloat, _ a: CGFloat = 1, _ dy: CGFloat = 0,
    _ dx: CGFloat = 0, stroke: CGFloat = 0
) {
    let base = canvas { b in
        b.translateBy(x: dx, y: dy)
        b.addPath(path)
        if stroke > 0 {
            b.setStrokeColor(color(rgb))
            b.setLineWidth(stroke)
            b.strokePath()
        } else {
            b.setFillColor(color(rgb))
            b.fillPath()
        }
    }
    let img = CIImage(cgImage: base).applyingGaussianBlur(sigma: Double(r))
    c.saveGState()
    c.translateBy(x: 0, y: 1024)
    c.scaleBy(x: 1, y: -1)
    c.setAlpha(a)
    c.draw(ci.createCGImage(img, from: square)!, in: square)
    c.restoreGState()
}
func line(_ c: CGContext, _ path: CGPath, _ w: CGFloat, _ n: Int, _ a: CGFloat = 1) {
    c.addPath(path)
    c.setLineWidth(w)
    c.setStrokeColor(color(n, a))
    c.strokePath()
}
func oval(_ x: CGFloat, _ y: CGFloat, _ rx: CGFloat, _ ry: CGFloat) -> CGPath {
    CGPath(ellipseIn: CGRect(x: x - rx, y: y - ry, width: rx * 2, height: ry * 2), transform: nil)
}
let shape = CGMutablePath()
let center = CGPoint(x: 379, y: 492)
let pose = CGAffineTransform(translationX: center.x, y: center.y).rotated(by: -13 * .pi / 180)
let face: (CGFloat, CGFloat, CGFloat, CGFloat) = (-42, -28, 0, 1.12)
// Only the side facing the portal stretches. Keep the face anchored to the circular half.
let power: CGFloat = 2.75
shape.addArc(
    center: center, radius: 281, startAngle: .pi / 2, endAngle: 1.5 * .pi, clockwise: false)
for i in 1...400 {
    let a = CGFloat(i - 200) * .pi / 400
    let x = max(0, cos(a))
    shape.addLine(
        to: CGPoint(
            x: center.x + 281 * x + 75 * pow(x, power), y: center.y + 281 * sin(a) + 5.4 * x * x))
}
shape.closeSubpath()
let body = shape
let cx: CGFloat = 655
let cy: CGFloat = 512
let rx: CGFloat = 256
let ry: CGFloat = 413
let outer = oval(cx, cy, rx, ry)
let rimScale: CGFloat = 1.25
let inner = oval(cx, cy, rx - 60 * rimScale, ry - 54.6 * rimScale)

// Each row of colors follows the picker order, from Ice to Graphite.
func drawLayers(in icon: URL, column: Int) throws {
    func tint(_ ice: Int, _ lavender: Int, _ lime: Int, _ mango: Int, _ berry: Int, _ graphite: Int)
        -> Int
    {
        [ice, lavender, lime, mango, berry, graphite][column]
    }
    let assets = icon.appending(path: "Assets")
    try FileManager.default.createDirectory(at: assets, withIntermediateDirectories: true)
    let root = assets.path + "/"
    func glass(_ c: CGContext, _ p: CGPath, _ box: CGRect) {
        let x = box.midX
        let y = box.midY
        clip(c, p) {
            fade(
                c,
                [
                    tint(0xb4f6ff, 0xe0c2ff, 0xeaff99, 0xffe3a1, 0xffbad7, 0xd4e1f3),
                    tint(0x49dcff, 0xb780ff, 0xb7ef43, 0xffaf38, 0xff719e, 0x99acbf),
                    tint(0x159fff, 0x9859e9, 0x85d42e, 0xff8024, 0xf73d7b, 0x718199),
                    tint(0x1558ec, 0x7029ca, 0x32902b, 0xe8480c, 0xcc0657, 0x3e4a67),
                ], CGPoint(x: x - 40, y: box.minY),
                CGPoint(x: x + 60, y: box.maxY))
            glow(
                c, x - 87, y - 140, 269, 240,
                tint(0xfcfeff, 0xfdf4ff, 0xfefffa, 0xfffefb, 0xfffcfd, 0xfcfdfe), 0.42)
            glow(
                c, x + 86, y, 210, 205,
                tint(0x36c5ff, 0xaf70f6, 0xa5e53b, 0xff9e31, 0xfc5e91, 0x8a9cb1), 0.67)
            glow(
                c, x - 9, y + 141, 239, 180,
                tint(0x1558ec, 0x7426d3, 0x32902b, 0xe8480c, 0xcc0657, 0x3e4a67), 0.87)
            glow(
                c, x + 240, y + 73, 151, 227,
                tint(0xa2f2ff, 0xe3b5ff, 0xe1fc8a, 0xffda8f, 0xffaecd, 0xcad8ea), 0.57)
            blur(
                c, p, tint(0xc5f7ff, 0xe6cbff, 0xeeffaf, 0xffe9b7, 0xffc9e0, 0xdde7f5), 37, 0.62, 0,
                0, stroke: 119)
            blur(
                c, p, tint(0xfdfeff, 0xfff7ff, 0xfefffc, 0xfffefc, 0xfffdfe, 0xfdfefe), 17, 1, 0, 0,
                stroke: 66)
            blur(
                c, p, tint(0x157ff6, 0x913de3, 0x60b52d, 0xf56719, 0xe4246b, 0x5a6883), 6, 0.84, 0,
                0, stroke: 16)
            blur(c, p, 0xffffff, 2, 0.86, 0, 0, stroke: 8)
            line(c, p, 9, tint(0x0537a1, 0x50138f, 0x1a5b26, 0x9c2a05, 0x8f0644, 0x1b263b), 0.80)
        }
    }
    try save(root + "Atmosphere") { c in
        glow(
            c, 211, 182, 598, 451, tint(0xbcf7ff, 0xdacbff, 0xecffa4, 0xffe6ac, 0xffc2db, 0xd8e4f4),
            0.18)
        glow(
            c, 448, 882, 587, 349, tint(0x79e8ff, 0xc1a2ed, 0xcef66a, 0xffc667, 0xff92b8, 0xb4c4d6),
            0.21)
        blur(
            c, outer, tint(0x033a8e, 0x4c157a, 0x205723, 0x8a2903, 0x860640, 0x182339), 28, 0.29, 26
        )
        blur(
            c, body, tint(0x023b85, 0x4b1a76, 0x225622, 0x822902, 0x82053f, 0x162238), 30, 0.21, 26)
    }
    try save(root + "Portal") { c in
        clip(c, outer) {
            fade(
                c,
                [
                    tint(0x8cecff, 0xd2abff, 0xd7f979, 0xffd07a, 0xff9fc2, 0xbecde0),
                    tint(0x158ffb, 0x904de7, 0x73c52d, 0xfa741f, 0xee3173, 0x66758e),
                    tint(0x2cbaff, 0xb16bf4, 0x9ce037, 0xff952d, 0xfb548b, 0x8394aa),
                    tint(0x1355e5, 0x7028c4, 0x308b2b, 0xe0450b, 0xc60655, 0x3b4663),
                ], CGPoint(x: 351, y: 96),
                CGPoint(x: 676, y: 898))
            glow(
                c, 782, 446, 193, 338,
                tint(0xaff5ff, 0xe7beff, 0xe7fe95, 0xffe09c, 0xffb6d4, 0xd1def0), 0.8)
            glow(
                c, 573, 845, 184, 171,
                tint(0x96efff, 0xdeb1ff, 0xdcfb81, 0xffd484, 0xffa6c7, 0xc3d2e4))
            blur(
                c, outer, tint(0xfdffff, 0xfff9ff, 0xfefffc, 0xfffefd, 0xfffdfe, 0xfefefe),
                12 * rimScale, 1, 0, 0, stroke: 47 * rimScale)
            blur(
                c, outer, tint(0x1566f0, 0x7837d8, 0x439e2c, 0xed5311, 0xd5115e, 0x485571), 4, 0.9,
                0, 0, stroke: 12)
            blur(
                c, inner, tint(0xfdffff, 0xfffaff, 0xfefffd, 0xfffefd, 0xfffefe, 0xfefeff),
                10 * rimScale, 1, 0, 0, stroke: 37 * rimScale)
            line(c, inner, 12, 0xffffff)
            line(
                c, outer, 9, tint(0x043996, 0x50177f, 0x1e5925, 0x912a04, 0x8a0642, 0x19253a), 0.73)
        }
        clip(c, inner) {
            fade(
                c,
                [
                    tint(0x156bf1, 0x7d37ce, 0x48a22c, 0xee5712, 0xd81561, 0x4c5974),
                    tint(0x4eddff, 0xbd87fc, 0xbaf047, 0xffb23d, 0xff75a1, 0x9cafc2),
                    tint(0x159fff, 0x9b58e8, 0x85d42e, 0xff8024, 0xf73d7b, 0x718199),
                    tint(0x1251dd, 0x6821be, 0x2d852a, 0xd9420b, 0xc00653, 0x37435e),
                ], CGPoint(x: cx - 26, y: cy - ry),
                CGPoint(x: cx + 25, y: cy + ry))
            glow(
                c, cx + 140, cy - 45, 223, ry,
                tint(0xb0f5ff, 0xeebeff, 0xe8fe96, 0xffe19d, 0xffb7d5, 0xd2dff1), 0.71)
            glow(
                c, cx - 120, cy - 22, 284, 166,
                tint(0x1561ee, 0x7c2ce0, 0x3d992b, 0xeb4f0f, 0xd20d5c, 0x45516e))
            blur(
                c, inner, tint(0x0538a3, 0x501193, 0x1b5d26, 0x9e2b05, 0x910645, 0x1c273c), 34,
                0.65, 14, 0, stroke: 52)
            blur(
                c, body, tint(0x033a8a, 0x431076, 0x215723, 0x862903, 0x840640, 0x172339), 34, 0.90,
                30, 28)
            glow(
                c, cx + 83, cy + ry * 0.34, rx * 0.61, ry * 0.62,
                tint(0x67e3ff, 0xce92ff, 0xc5f35b, 0xffbe55, 0xff85ae, 0xaabbce), 0.29)
            fill(c, inner, tint(0x033a8a, 0x431076, 0x215723, 0x862903, 0x840640, 0x172339), 0.19)
            blur(
                c, inner, tint(0xc9f8ff, 0xeccfff, 0xefffb6, 0xffebbd, 0xffcee3, 0xdfe9f6), 5, 0.8,
                0, 0, stroke: 12)
        }
    }
    try save(root + "Glass") { c in
        glass(c, body, CGRect(x: 98, y: 211, width: 562, height: 562))
    }
    try save(root + "Face") { c in
        c.concatenate(pose)
        let (x, y, a, s) = face
        c.translateBy(x: x, y: y)
        c.rotate(by: a)
        c.scaleBy(x: s, y: s)
        for x: CGFloat in [-82, 82] {
            let p = CGPath(
                roundedRect: CGRect(x: x - 39, y: -63, width: 78, height: 126), cornerWidth: 39,
                cornerHeight: 39, transform: nil)
            clip(c, p) {
                fade(
                    c,
                    [
                        tint(0x003d73, 0x48207b, 0x285220, 0x702800, 0x79053b, 0x132036),
                        tint(0x002759, 0x280958, 0x173c19, 0x521a04, 0x5a032f, 0x0c1526),
                        tint(0x001443, 0x150333, 0x092913, 0x390e07, 0x3f0225, 0x060b18),
                    ], CGPoint(x: x - 28, y: -55),
                    CGPoint(x: x + 20, y: 41))
            }
            fill(c, oval(x - 11, -36, 10, 10), 0xffffff, 0.95)
        }
    }
}

guard CommandLine.arguments.count == 2,
    FileManager.default.isExecutableFile(atPath: CommandLine.arguments[1])
else {
    print("Pass the path to Icon Composer’s ictool. See docs/macos.md.")
    exit(1)
}
let resources = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
let source = resources.appending(path: "AppIcon.icon")
let output = resources.appending(path: "Icons")
let files = FileManager.default
let temporary = files.temporaryDirectory.appending(path: UUID().uuidString)
try files.createDirectory(at: temporary, withIntermediateDirectories: true)
defer { try? files.removeItem(at: temporary) }
try files.createDirectory(at: output, withIntermediateDirectories: true)

let darkOutput = output.appending(path: "Dark")
try files.createDirectory(at: darkOutput, withIntermediateDirectories: true)

let palettes: [(String, [String], [String])] = [
    ("Ice", [], []),  // Uses the gradients defined in Icon Composer.
    (
        "Lavender", ["srgb:0.96078,0.93725,1.00000,1", "srgb:0.87059,0.81569,0.98039,1"],
        ["srgb:0.18,0.15,0.21,1", "srgb:0.056,0.037,0.08,1"]
    ),
    (
        "Lime", ["srgb:0.97647,1.00000,0.91373,1", "srgb:0.88627,0.95294,0.74510,1"],
        ["srgb:0.19055,0.20488,0.16020,1", "srgb:0.05938,0.06385,0.04992,1"]
    ),
    (
        "Mango", ["srgb:1.00000,0.97255,0.93333,1", "srgb:1.00000,0.87059,0.77255,1"],
        ["srgb:0.21500,0.18718,0.16610,1", "srgb:0.06700,0.05833,0.05176,1"]
    ),
    (
        "Berry", ["srgb:1.00000,0.94510,0.96863,1", "srgb:1.00000,0.80392,0.86667,1"],
        ["srgb:0.21500,0.17284,0.18633,1", "srgb:0.06700,0.05386,0.05807,1"]
    ),
    (
        "Graphite", ["srgb:0.95294,0.96471,0.98039,1", "srgb:0.83529,0.86275,0.90588,1"],
        ["srgb:0.17959,0.18549,0.19476,1", "srgb:0.05596,0.05780,0.06069,1"]
    ),
]

func export(_ icon: URL, appearance: String, size: Int) throws -> CGImage {
    let png = temporary.appending(path: "Export.png")
    let tool = Process()
    tool.executableURL = URL(fileURLWithPath: CommandLine.arguments[1])
    tool.arguments = [
        icon.path, "--export-image", "--platform", "macOS", "--rendition", appearance,
        "--width", String(size), "--height", String(size), "--scale", "1", "--output-file",
        png.path,
    ]
    tool.standardOutput = FileHandle.nullDevice
    try tool.run()
    tool.waitUntilExit()
    guard tool.terminationStatus == 0,
        let image = NSBitmapImageRep(data: try Data(contentsOf: png))?.cgImage
    else {
        throw CocoaError(.fileReadCorruptFile)
    }
    return image
}

for (column, palette) in palettes.enumerated() {
    let (name, light, dark) = palette
    let icon = column == 0 ? source : temporary.appending(path: name + ".icon")
    try drawLayers(in: icon, column: column)
    if column != 0 {
        let template = try Data(contentsOf: source.appending(path: "icon.json"))
        var json = try JSONSerialization.jsonObject(with: template) as! [String: Any]
        json["fill"] = ["linear-gradient": light]
        json["fill-specializations"] = [["appearance": "dark", "value": ["linear-gradient": dark]]]
        try JSONSerialization.data(withJSONObject: json).write(
            to: icon.appending(path: "icon.json"))
    }
    for appearance in ["Default", "Dark"] {
        let image = try export(icon, appearance: appearance, size: 96)
        let png = NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:])!
        try png.write(to: output.appending(path: "\(name)-\(appearance).png"))
        guard name != "Ice" else { continue }

        // Finder expects the transparent margin and shadow baked into custom icons.
        let tile = try export(icon, appearance: appearance, size: 824)
        let folder = appearance == "Dark" ? darkOutput : output
        try save(folder.appending(path: name).path) { c in
            c.translateBy(x: 0, y: 1024)
            c.scaleBy(x: 1, y: -1)
            c.setShadow(offset: CGSize(width: 0, height: -10), blur: 20, color: color(0, 0.25))
            c.draw(tile, in: CGRect(x: 100, y: 100, width: 824, height: 824))
        }
    }
}
