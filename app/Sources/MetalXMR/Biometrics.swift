import CryptoKit
import Foundation
import LocalAuthentication
import Security

/// Déverrouillage par Touch ID.
///
/// Le mot de passe du coffre est chiffré (AES-GCM) avec une clé dérivée d'un échange ECDH avec une
/// clé du Secure Enclave. Cette clé ne quitte jamais la puce et ne peut servir qu'après une
/// empreinte reconnue (`biometryCurrentSet` : ajouter ou retirer une empreinte l'invalide).
/// Le fichier écrit sur disque est inutilisable sur un autre Mac ou sans le doigt de l'utilisateur.
enum Biometrics {
  struct Sealed: Codable {
    /// Clé du Secure Enclave, sous forme chiffrée par la puce (pas la clé elle-même).
    var key: Data
    /// Clé publique éphémère de l'échange.
    var ephemeral: Data
    /// Mot de passe chiffré (nonce + texte + étiquette).
    var box: Data
    /// 2 : le mot de passe est complété à une taille fixe avant chiffrement. Absent : ancien
    /// format, où la taille du fichier trahissait la longueur du mot de passe.
    var version: Int?
  }

  /// Mot de passe sorti de Touch ID. `legacy` : le fichier est à l'ancien format et doit être
  /// réécrit (voir `enroll`).
  struct Unlocked {
    let password: String
    let legacy: Bool
  }

  /// Taille des blocs de remplissage : tout mot de passe courant donne un fichier identique.
  private static let paddingBlock = 256

  /// Longueur (2 octets) + mot de passe + zéros jusqu'à un multiple de `paddingBlock`.
  static func pad(_ password: String) -> Data? {
    let bytes = Data(password.utf8)
    guard bytes.count <= Int(UInt16.max) else { return nil }
    var out = Data([UInt8(bytes.count >> 8), UInt8(bytes.count & 0xff)])
    out.append(bytes)
    let total = ((out.count + paddingBlock - 1) / paddingBlock) * paddingBlock
    out.append(Data(count: total - out.count))
    return out
  }

  static func unpad(_ data: Data) -> String? {
    let bytes = [UInt8](data)
    guard bytes.count >= 2 else { return nil }
    let length = Int(bytes[0]) << 8 | Int(bytes[1])
    guard bytes.count >= 2 + length else { return nil }
    return String(bytes: bytes[2 ..< 2 + length], encoding: .utf8)
  }

  enum Failure: LocalizedError {
    case cancelled
    case invalidated
    case other(String)

    var errorDescription: String? {
      switch self {
      case .cancelled: t("Touch ID annulé", "Touch ID cancelled")
      case .invalidated:
        t(
          "Vos empreintes ont changé : entrez le mot de passe pour réactiver Touch ID.",
          "Your fingerprints changed: enter your password to turn Touch ID back on.")
      case .other(let message): message
      }
    }
  }

  /// Touch ID présent, empreintes enregistrées et Secure Enclave disponible.
  static var available: Bool {
    SecureEnclave.isAvailable && LAContext().canEvaluatePolicy(.deviceOwnerAuthenticationWithBiometrics, error: nil)
  }

  static func file(_ dir: URL, _ net: String) -> URL {
    dir.appendingPathComponent("touchid-\(net).bin")
  }

  static func isEnrolled(_ dir: URL, _ net: String) -> Bool {
    FileManager.default.fileExists(atPath: file(dir, net).path)
  }

  private static func symmetricKey(_ secret: SharedSecret, _ net: String) -> SymmetricKey {
    secret.hkdfDerivedSymmetricKey(
      using: SHA256.self, salt: Data("MetalXMR Touch ID v1".utf8), sharedInfo: Data(net.utf8), outputByteCount: 32)
  }

  /// Enregistre le mot de passe derrière Touch ID. Ne demande pas l'empreinte.
  static func enroll(password: String, dir: URL, net: String) throws {
    var error: Unmanaged<CFError>?
    guard
      let access = SecAccessControlCreateWithFlags(
        nil, kSecAttrAccessibleWhenUnlockedThisDeviceOnly, [.privateKeyUsage, .biometryCurrentSet], &error)
    else { throw Failure.other(t("Contrôle d'accès Touch ID impossible", "Could not set up Touch ID access control")) }

    let key = try SecureEnclave.P256.KeyAgreement.PrivateKey(accessControl: access)
    let ephemeral = P256.KeyAgreement.PrivateKey()
    let secret = try ephemeral.sharedSecretFromKeyAgreement(with: key.publicKey)
    guard let padded = pad(password),
      let box = try AES.GCM.seal(padded, using: symmetricKey(secret, net)).combined
    else {
      throw Failure.other(t("Chiffrement impossible", "Encryption failed"))
    }
    let sealed = Sealed(
      key: key.dataRepresentation, ephemeral: ephemeral.publicKey.rawRepresentation, box: box, version: 2)
    let data = try PropertyListEncoder().encode(sealed)

    let url = file(dir, net)
    try data.write(to: url, options: [.atomic, .completeFileProtection])
    try FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: url.path)
  }

  /// Demande l'empreinte et renvoie le mot de passe. `reason` complète la phrase affichée par
  /// macOS (« MetalXMR souhaite … »).
  static func unlock(dir: URL, net: String, reason: String) async throws -> Unlocked {
    let data = try Data(contentsOf: file(dir, net))
    let sealed = try PropertyListDecoder().decode(Sealed.self, from: data)

    let context = LAContext()
    context.localizedFallbackTitle = ""  // pas de bouton « mot de passe du Mac » : on a le nôtre
    do {
      try await context.evaluatePolicy(
        .deviceOwnerAuthenticationWithBiometrics,
        localizedReason: reason)
    } catch let error as LAError {
      switch error.code {
      case .userCancel, .appCancel, .systemCancel, .userFallback: throw Failure.cancelled
      default: throw Failure.other(error.localizedDescription)
      }
    }

    // Le contexte déjà validé autorise l'usage de la clé sans seconde demande.
    do {
      let key = try SecureEnclave.P256.KeyAgreement.PrivateKey(
        dataRepresentation: sealed.key, authenticationContext: context)
      let ephemeral = try P256.KeyAgreement.PublicKey(rawRepresentation: sealed.ephemeral)
      let secret = try key.sharedSecretFromKeyAgreement(with: ephemeral)
      let plain = try AES.GCM.open(AES.GCM.SealedBox(combined: sealed.box), using: symmetricKey(secret, net))
      let legacy = sealed.version != 2
      guard let password = legacy ? String(data: plain, encoding: .utf8) : unpad(plain) else {
        throw Failure.invalidated
      }
      return Unlocked(password: password, legacy: legacy)
    } catch {
      // Empreintes modifiées (clé invalidée) ou fichier altéré : on repart du mot de passe.
      remove(dir: dir, net: net)
      throw Failure.invalidated
    }
  }

  /// Oublie le mot de passe de tous les wallets (Touch ID désactivé).
  static func removeAll(dir: URL) {
    let files = (try? FileManager.default.contentsOfDirectory(at: dir, includingPropertiesForKeys: nil)) ?? []
    for file in files where file.lastPathComponent.hasPrefix("touchid-") && file.pathExtension == "bin" {
      try? FileManager.default.removeItem(at: file)
    }
  }

  static func remove(dir: URL, net: String) {
    try? FileManager.default.removeItem(at: file(dir, net))
  }
}
