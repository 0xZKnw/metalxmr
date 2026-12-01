// Signe une release : lit la clé privée Ed25519 (base64) sur l'entrée standard, affiche la
// signature (base64) du message « MetalXMR update v1\n<nom du DMG>\n<sha256 hex> ».
//   security find-generic-password -a metalxmr-release -s metalxmr-release-signing -w \
//     | swift scripts/sign-update.swift <nom du DMG> <sha256 hex>
import CryptoKit
import Foundation

let args = CommandLine.arguments
guard args.count == 3, args[2].count == 64 else {
  FileHandle.standardError.write("usage: sign-update.swift <asset> <sha256>\n".data(using: .utf8)!)
  exit(2)
}
let input = String(data: FileHandle.standardInput.readDataToEndOfFile(), encoding: .utf8)?
  .trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
guard let raw = Data(base64Encoded: input), let key = try? Curve25519.Signing.PrivateKey(rawRepresentation: raw) else {
  FileHandle.standardError.write("clé privée illisible\n".data(using: .utf8)!)
  exit(1)
}
let message = Data("MetalXMR update v1\n\(args[1])\n\(args[2].lowercased())".utf8)
let signature = try key.signature(for: message)
guard key.publicKey.isValidSignature(signature, for: message) else { exit(1) }
print(signature.base64EncodedString())
