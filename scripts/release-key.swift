// Clé privée Ed25519 des releases, protégée par le Secure Enclave.
//
// La clé est chiffrée (AES-GCM) avec une clé dérivée d'un échange ECDH avec une clé du Secure
// Enclave qui exige Touch ID ou le mot de passe du Mac à chaque usage. Le fichier écrit sur disque
// est inutilisable sans cette confirmation : un programme malveillant qui tourne sous le même
// compte ne peut plus signer de mise à jour en silence, ce qu'il pouvait faire quand la clé était
// un simple élément du trousseau lisible par `security find-generic-password -w`.
//
// À lancer depuis la racine du dépôt :
//   swift scripts/release-key.swift status
//   swift scripts/release-key.swift protect          migration, une fois : trousseau -> fichier scellé
//   swift scripts/release-key.swift sign <asset> <sha256 hex>
//   swift scripts/release-key.swift forget-legacy    supprime l'ancienne clé en clair du trousseau
//
// La clé du Secure Enclave ne quitte pas ce Mac : si la machine est perdue, le fichier scellé est
// irrécupérable. Gardez une copie hors ligne de la clé privée AVANT `forget-legacy`.
import CryptoKit
import Foundation
import LocalAuthentication
import Security

let legacyAccount = "metalxmr-release"
let legacyService = "metalxmr-release-signing"
let publicKeyFile = "scripts/release-public-key.txt"

/// Touch ID ou mot de passe du Mac. Pas `biometryCurrentSet` : la clé doit survivre à l'ajout
/// d'une empreinte, la perdre couperait les mises à jour de tous les utilisateurs.
let accessFlags: SecAccessControlCreateFlags = [.privateKeyUsage, .userPresence]

struct Sealed: Codable {
  /// Clé du Secure Enclave, sous forme chiffrée par la puce.
  var key: Data
  /// Clé publique éphémère de l'échange.
  var ephemeral: Data
  /// Clé privée Ed25519 chiffrée (nonce + texte + étiquette).
  var box: Data
}

struct Failure: Error, CustomStringConvertible {
  let description: String
  init(_ description: String) { self.description = description }
}

var sealedURL: URL {
  FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
    .appendingPathComponent("MetalXMR Release/signing-key.sealed")
}

func symmetricKey(_ secret: SharedSecret) -> SymmetricKey {
  secret.hkdfDerivedSymmetricKey(
    using: SHA256.self, salt: Data("MetalXMR release key v1".utf8), sharedInfo: Data(), outputByteCount: 32)
}

/// Clé publique attendue : celle que l'app embarque. Toute clé manipulée ici doit lui correspondre.
func expectedPublicKey() throws -> Data {
  guard let text = try? String(contentsOfFile: publicKeyFile, encoding: .utf8),
    let data = Data(base64Encoded: text.trimmingCharacters(in: .whitespacesAndNewlines)), data.count == 32
  else { throw Failure("\(publicKeyFile) introuvable ou illisible (lancez le script depuis la racine du dépôt)") }
  return data
}

func checked(_ raw: Data) throws -> Curve25519.Signing.PrivateKey {
  guard let key = try? Curve25519.Signing.PrivateKey(rawRepresentation: raw) else {
    throw Failure("clé privée illisible")
  }
  guard key.publicKey.rawRepresentation == (try expectedPublicKey()) else {
    throw Failure("cette clé privée ne correspond pas à \(publicKeyFile)")
  }
  return key
}

func seal(_ raw: Data, flags: SecAccessControlCreateFlags) throws -> Sealed {
  guard SecureEnclave.isAvailable else { throw Failure("Secure Enclave indisponible sur ce Mac") }
  guard
    let access = SecAccessControlCreateWithFlags(nil, kSecAttrAccessibleWhenUnlockedThisDeviceOnly, flags, nil)
  else { throw Failure("contrôle d'accès impossible") }
  let key = try SecureEnclave.P256.KeyAgreement.PrivateKey(accessControl: access)
  let ephemeral = P256.KeyAgreement.PrivateKey()
  let secret = try ephemeral.sharedSecretFromKeyAgreement(with: key.publicKey)
  guard let box = try AES.GCM.seal(raw, using: symmetricKey(secret)).combined else {
    throw Failure("chiffrement impossible")
  }
  return Sealed(key: key.dataRepresentation, ephemeral: ephemeral.publicKey.rawRepresentation, box: box)
}

/// Demande Touch ID (ou le mot de passe du Mac) et renvoie la clé privée.
func unseal(_ sealed: Sealed, reason: String) throws -> Data {
  let context = LAContext()
  context.localizedReason = reason
  let key = try SecureEnclave.P256.KeyAgreement.PrivateKey(
    dataRepresentation: sealed.key, authenticationContext: context)
  let ephemeral = try P256.KeyAgreement.PublicKey(rawRepresentation: sealed.ephemeral)
  let secret = try key.sharedSecretFromKeyAgreement(with: ephemeral)
  return try AES.GCM.open(AES.GCM.SealedBox(combined: sealed.box), using: symmetricKey(secret))
}

func writeSealed(_ sealed: Sealed, to url: URL) throws {
  let dir = url.deletingLastPathComponent()
  try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
  try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: dir.path)
  try PropertyListEncoder().encode(sealed).write(to: url, options: [.atomic])
  try FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: url.path)
}

func readSealed(_ url: URL) throws -> Sealed {
  guard let data = try? Data(contentsOf: url) else {
    throw Failure("clé scellée absente : lancez `swift scripts/release-key.swift protect`")
  }
  return try PropertyListDecoder().decode(Sealed.self, from: data)
}

var legacyQuery: [String: Any] {
  [kSecClass as String: kSecClassGenericPassword, kSecAttrAccount as String: legacyAccount,
   kSecAttrService as String: legacyService]
}

func legacyExists() -> Bool {
  SecItemCopyMatching(legacyQuery as CFDictionary, nil) == errSecSuccess
}

/// Clé privée de l'ancien élément du trousseau (texte base64). macOS peut demander le mot de
/// passe du trousseau.
func readLegacy() throws -> Data {
  var query = legacyQuery
  query[kSecReturnData as String] = true
  var item: CFTypeRef?
  let status = SecItemCopyMatching(query as CFDictionary, &item)
  guard status == errSecSuccess, let data = item as? Data, let text = String(data: data, encoding: .utf8),
    let raw = Data(base64Encoded: text.trimmingCharacters(in: .whitespacesAndNewlines))
  else { throw Failure("ancienne clé introuvable dans le trousseau (code \(status))") }
  return raw
}

func signature(with key: Curve25519.Signing.PrivateKey, asset: String, sha256: String) throws -> String {
  let message = Data("MetalXMR update v1\n\(asset)\n\(sha256.lowercased())".utf8)
  let signature = try key.signature(for: message)
  guard key.publicKey.isValidSignature(signature, for: message) else { throw Failure("signature invalide") }
  return signature.base64EncodedString()
}

func say(_ text: String) {
  FileHandle.standardError.write(Data((text + "\n").utf8))
}

func main(_ args: [String]) throws {
  switch args.first {
  case "status":
    let sealed = FileManager.default.fileExists(atPath: sealedURL.path)
    say("clé scellée (Secure Enclave) : \(sealed ? "présente" : "absente") — \(sealedURL.path)")
    say("ancienne clé en clair dans le trousseau : \(legacyExists() ? "PRÉSENTE (lisible sans confirmation)" : "absente")")
    // Code de sortie : 0 si la clé scellée existe, 3 sinon.
    exit(sealed ? 0 : 3)

  case "protect":
    guard !FileManager.default.fileExists(atPath: sealedURL.path) else {
      throw Failure("une clé scellée existe déjà : \(sealedURL.path)")
    }
    let raw = try readLegacy()
    _ = try checked(raw)
    try writeSealed(try seal(raw, flags: accessFlags), to: sealedURL)
    say("Clé scellée écrite : \(sealedURL.path)")
    say("Elle exige désormais Touch ID ou le mot de passe du Mac à chaque signature.")
    say("")
    say("Étapes suivantes :")
    say("  1. Gardez une copie hors ligne de la clé privée (papier, clé USB chiffrée rangée ailleurs) :")
    say("     le fichier scellé ne fonctionne que sur ce Mac.")
    say("  2. Puis supprimez l'ancienne clé en clair : swift scripts/release-key.swift forget-legacy")

  case "sign":
    guard args.count == 3, args[2].count == 64, args[2].allSatisfy(\.isHexDigit) else {
      throw Failure("usage : release-key.swift sign <asset> <sha256 hex>")
    }
    let raw = try unseal(try readSealed(sealedURL), reason: "signer la release \(args[1])")
    print(try signature(with: try checked(raw), asset: args[1], sha256: args[2]))

  case "forget-legacy":
    guard legacyExists() else {
      say("Aucune ancienne clé dans le trousseau.")
      return
    }
    // La clé scellée doit être prouvée utilisable avant de détruire l'autre copie.
    let raw = try unseal(try readSealed(sealedURL), reason: "vérifier la clé scellée avant de supprimer l'ancienne")
    _ = try checked(raw)
    let status = SecItemDelete(legacyQuery as CFDictionary)
    guard status == errSecSuccess else { throw Failure("suppression impossible (code \(status))") }
    say("Ancienne clé supprimée du trousseau. La clé scellée a été vérifiée juste avant.")

  default:
    throw Failure("usage : release-key.swift status | protect | sign <asset> <sha256> | forget-legacy")
  }
}

do {
  try main(Array(CommandLine.arguments.dropFirst()))
} catch {
  say("erreur : \(error)")
  exit(1)
}
