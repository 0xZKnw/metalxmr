// Dessine l'icône (logo Monero sur plaque noire) et génère AppIcon.icns :
//   swift render.swift && iconutil -c icns AppIcon.iconset -o AppIcon.icns && rm -rf AppIcon.iconset
import AppKit

let dir = URL(fileURLWithPath: CommandLine.arguments[0]).deletingLastPathComponent()

/// Dessine l'icône dans un canevas 1024 × 1024 (origine en haut à gauche).
func draw(_ cg: CGContext) {
  // Plaque macOS : 824 × 824 centrée, coins arrondis.
  cg.setFillColor(CGColor(gray: 0, alpha: 1))
  cg.addPath(CGPath(roundedRect: CGRect(x: 100, y: 100, width: 824, height: 824),
                    cornerWidth: 185, cornerHeight: 185, transform: nil))
  cg.fillPath()

  // Logo Monero dans son repère d'origine (disque de rayon 1878), ramené à 560 px.
  cg.saveGState()
  cg.translateBy(x: 232, y: 232)
  cg.scaleBy(x: 560 / 3756, y: 560 / 3756)
  cg.addEllipse(in: CGRect(x: 0, y: 0, width: 3756, height: 3756))
  cg.clip()
  func poly(_ pts: [(CGFloat, CGFloat)], _ hex: UInt32) {
    cg.setFillColor(CGColor(red: CGFloat(hex >> 16 & 0xff) / 255, green: CGFloat(hex >> 8 & 0xff) / 255,
                            blue: CGFloat(hex & 0xff) / 255, alpha: 1))
    cg.addLines(between: pts.map { CGPoint(x: $0.0, y: $0.1) })
    cg.closePath()
    cg.fillPath()
  }
  poly([(0, 0), (3756, 0), (3756, 2471), (3099, 2471), (3099, 891), (1878, 2112),
        (657, 891), (657, 2471), (0, 2471)], 0xF26822)
  poly([(0, 2854), (1064, 2854), (1064, 1859), (1878, 2673), (2692, 1859),
        (2692, 2854), (3756, 2854), (3756, 3756), (0, 3756)], 0x4D4D4D)
  cg.restoreGState()
}

let set = dir.appendingPathComponent("AppIcon.iconset")
try? FileManager.default.removeItem(at: set)
try! FileManager.default.createDirectory(at: set, withIntermediateDirectories: true)
for base in [16, 32, 128, 256, 512] {
  for scale in [1, 2] {
    let px = base * scale
    let cg = CGContext(data: nil, width: px, height: px, bitsPerComponent: 8, bytesPerRow: 0,
                       space: CGColorSpace(name: CGColorSpace.sRGB)!,
                       bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
    cg.translateBy(x: 0, y: CGFloat(px))
    cg.scaleBy(x: CGFloat(px) / 1024, y: -CGFloat(px) / 1024)
    draw(cg)
    let name = scale == 1 ? "icon_\(base)x\(base).png" : "icon_\(base)x\(base)@2x.png"
    let rep = NSBitmapImageRep(cgImage: cg.makeImage()!)
    try! rep.representation(using: .png, properties: [:])!.write(to: set.appendingPathComponent(name))
  }
}
