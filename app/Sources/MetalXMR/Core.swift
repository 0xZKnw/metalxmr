import CMetalXMR
import Foundation

struct CoreError: LocalizedError {
  let message: String
  var errorDescription: String? { message }
}

/// Pont vers la bibliothèque Rust : une commande JSON, une réponse JSON.
enum Core {
  private static let queue = DispatchQueue(label: "metalxmr.core", qos: .userInitiated, attributes: .concurrent)

  @discardableResult
  static func call(_ cmd: String, _ params: [String: Any] = [:]) async throws -> [String: Any] {
    let value = try await callAny(cmd, params)
    return value as? [String: Any] ?? [:]
  }

  static func callAny(_ cmd: String, _ params: [String: Any] = [:]) async throws -> Any {
    var request = params
    request["cmd"] = cmd
    let body = try JSONSerialization.data(withJSONObject: request)
    return try await withCheckedThrowingContinuation { continuation in
      queue.async {
        let response: Data? = body.withUnsafeBytes { raw -> Data? in
          // Chaîne C terminée par un octet nul.
          var bytes = [UInt8]()
          bytes.reserveCapacity(raw.count + 1)
          bytes.append(contentsOf: raw)
          bytes.append(0)
          // La requête peut contenir le mot de passe ou la phrase secrète : copie effacée après usage.
          defer { bytes.withUnsafeMutableBytes { _ = memset_s($0.baseAddress, $0.count, 0, $0.count) } }
          return bytes.withUnsafeBufferPointer { buffer -> Data? in
            let pointer = UnsafeRawPointer(buffer.baseAddress!).assumingMemoryBound(to: CChar.self)
            guard let out = metalxmr_call(pointer) else { return nil }
            defer { metalxmr_free(out) }
            return Data(bytes: out, count: strlen(out))
          }
        }
        guard let response,
          let json = try? JSONSerialization.jsonObject(with: response) as? [String: Any]
        else {
          continuation.resume(throwing: CoreError(message: t("Réponse illisible du moteur", "Unreadable response from the engine")))
          return
        }
        if json["ok"] as? Bool == true {
          continuation.resume(returning: json["data"] ?? [:])
        } else {
          continuation.resume(throwing: CoreError(message: json["error"] as? String ?? t("Erreur inconnue", "Unknown error")))
        }
      }
    }
  }
}
