import CMetalXMR
import Foundation

struct CoreError: LocalizedError {
  let message: String
  /// Code stable du moteur, indépendant de la langue : "locked" (aucun wallet ouvert) ou
  /// "bad_password".
  var code: String?
  var errorDescription: String? { message }
}

/// Pont vers la bibliothèque Rust : une commande JSON, une réponse JSON.
enum Core {
  private static let queue = DispatchQueue(label: "metalxmr.core", qos: .userInitiated, attributes: .concurrent)

  /// Appel synchrone sans secret, pour la fermeture de l'app : arrête P2Pool et le mineur avant
  /// que le processus ne disparaisse (un P2Pool orphelin continuerait sinon à tourner).
  static func callBlocking(_ cmd: String) {
    guard let data = try? JSONSerialization.data(withJSONObject: ["cmd": cmd]),
      let request = String(data: data, encoding: .utf8)
    else { return }
    request.withCString { if let out = metalxmr_call($0) { metalxmr_free(out) } }
  }

  @discardableResult
  static func call(_ cmd: String, _ params: [String: Any] = [:]) async throws -> [String: Any] {
    let value = try await callAny(cmd, params)
    return value as? [String: Any] ?? [:]
  }

  static func callAny(_ cmd: String, _ params: [String: Any] = [:]) async throws -> Any {
    var request = params
    request["cmd"] = cmd
    let encoded = try JSONSerialization.data(withJSONObject: request)
    return try await withCheckedThrowingContinuation { continuation in
      queue.async {
        // La requête peut contenir le mot de passe ou la phrase secrète, la réponse la phrase
        // secrète : les deux tampons sont effacés dès qu'ils ont servi.
        var body = encoded
        defer { body.resetBytes(in: 0 ..< body.count) }
        var response: Data? = body.withUnsafeBytes { raw -> Data? in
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
        defer { if let count = response?.count { response?.resetBytes(in: 0 ..< count) } }
        guard let data = response,
          let json = try? JSONSerialization.jsonObject(with: data) as? [String: Any]
        else {
          continuation.resume(throwing: CoreError(message: t("Réponse illisible du moteur", "Unreadable response from the engine")))
          return
        }
        if json["ok"] as? Bool == true {
          continuation.resume(returning: json["data"] ?? [:])
        } else {
          continuation.resume(throwing: CoreError(
            message: json["error"] as? String ?? t("Erreur inconnue", "Unknown error"), code: json["code"] as? String))
        }
      }
    }
  }
}
