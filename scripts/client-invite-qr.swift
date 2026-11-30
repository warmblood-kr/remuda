import AppKit
import CoreImage
import CoreImage.CIFilterBuiltins
import Foundation

func showInvitation() throws {
    let input = FileHandle.standardInput.readDataToEndOfFile()
    guard input.count <= 512,
          let text = String(data: input, encoding: .utf8) else {
        throw CocoaError(.fileReadCorruptFile)
    }
    let line = text.trimmingCharacters(in: .newlines)
    guard line.hasPrefix("remuda-client-join-v1 ") || line.hasPrefix("remuda-operator-join-v1 "),
          !line.contains(where: { $0.isNewline }),
          let encoded = line.addingPercentEncoding(withAllowedCharacters: .alphanumerics)
    else {
        throw CocoaError(.fileReadCorruptFile)
    }

    let filter = CIFilter.qrCodeGenerator()
    filter.message = Data("remuda-ipad://pair?invite=\(encoded)".utf8)
    filter.correctionLevel = "M"
    guard let qr = filter.outputImage else { throw CocoaError(.fileWriteUnknown) }
    let context = CIContext()
    if CommandLine.arguments.count == 3, CommandLine.arguments[1] == "--png" {
        let pad = qr.extent.insetBy(dx: -4, dy: -4)
        let white = CIImage(color: .white).cropped(to: pad)
        let image = qr.composited(over: white).samplingNearest()
            .transformed(by: CGAffineTransform(scaleX: 8, y: 8))
        guard let pixels = context.createCGImage(image, from: image.extent),
              let png = NSBitmapImageRep(cgImage: pixels).representation(using: .png, properties: [:])
        else { throw CocoaError(.fileWriteUnknown) }
        try png.write(to: URL(fileURLWithPath: CommandLine.arguments[2]))
        return
    }
    guard CommandLine.arguments.count == 1 else { throw CocoaError(.fileWriteUnknown) }
    let size = Int(qr.extent.width)
    var modules = [UInt8](repeating: 255, count: size * size)
    modules.withUnsafeMutableBytes {
        context.render(qr, toBitmap: $0.baseAddress!, rowBytes: size, bounds: qr.extent,
                       format: .L8, colorSpace: CGColorSpaceCreateDeviceGray())
    }

    let margin = 4
    for y in (-margin ..< size + margin).reversed() {
        var row = ""
        var wasDark: Bool? = nil
        for x in -margin ..< size + margin {
            let dark = x >= 0 && x < size && y >= 0 && y < size && modules[y * size + x] < 128
            if dark != wasDark {
                row += dark ? "\u{1b}[40m" : "\u{1b}[107m"
                wasDark = dark
            }
            row += "  "
        }
        print(row + "\u{1b}[0m")
    }
}

do {
    try showInvitation()
} catch {
    FileHandle.standardError.write(Data("Expected one client invitation on standard input.\n".utf8))
    exit(1)
}
