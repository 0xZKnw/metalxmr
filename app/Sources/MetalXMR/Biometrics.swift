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
    guard let box = try AES.GCM.seal(Data(password.utf8), using: symmetricKey(secret, net)).combined else {
      throw Failure.other(t("Chiffrement impossible", "Encryption failed"))
    }
    let sealed = Sealed(key: key.dataRepresentation, ephemeral: ephemeral.publicKey.rawRepresentation, box: box)
    let data = try PropertyListEncoder().encode(sealed)

    let url = file(dir, net)
    try data.write(to: url, options: [.atomic, .completeFileProtection])
    try FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: url.path)
  }

  /// Demande l'empreinte et renvoie le mot de passe.
  static func unlock(dir: URL, net: String) async throws -> String {
    let data = try Data(contentsOf: file(dir, net))
    let sealed = try PropertyListDecoder().decode(Sealed.self, from: data)

    let context = LAContext()
    context.localizedFallbackTitle = ""  // pas de bouton « mot de passe du Mac » : on a le nôtre
    do {
      try await context.evaluatePolicy(
        .deviceOwnerAuthenticationWithBiometrics,
        localizedReason: t("déverrouiller votre portefeuille", "unlock your wallet"))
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
      guard let password = String(data: plain, encoding: .utf8) else { throw Failure.invalidated }
      return password
    } catch {
      // Empreintes modifiées (clé invalidée) ou fichier altéré : on repart du mot de passe.
      remove(dir: dir, net: net)
      throw Failure.invalidated
    }
  }

  static func remove(dir: URL, net: String) {
    try? FileManager.default.removeItem(at: file(dir, net))
  }
}
