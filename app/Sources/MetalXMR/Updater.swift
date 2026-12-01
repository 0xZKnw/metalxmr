import CryptoKit
import Darwin
import Foundation
import Security

// Mises à jour automatiques, sur le modèle de MLXL3 Desktop :
// - la source est l'API des releases GitHub du dépôt (aucun serveur à nous) ;
// - le DMG est vérifié par sa taille, son SHA-256 (empreinte calculée par GitHub) et, en plus,
//   une signature Ed25519 dont la clé privée ne quitte pas la machine de build : un compte GitHub
//   compromis ne suffit pas à pousser une fausse version ;
// - tout le trafic passe par Tor (moteur Rust), comme le reste de l'app ;
// - l'installation remplace l'app en place via un petit script, garde une copie de secours et
//   relance la nouvelle version.

enum UpdateChannel: String, CaseIterable, Sendable { case stable, beta }

struct UpdateAsset: Sendable, Equatable {
  let name: String
  let url: String
  let size: Int64
  let digest: String
}

struct UpdateRelease: Sendable, Equatable {
  let version: String
  let tag: String
  let title: String
  let notes: String
  let pageURL: URL
  let asset: UpdateAsset
  let signature: UpdateAsset

  var build: Int {
    guard let range = asset.name.range(of: #"-b([0-9]+)-"#, options: .regularExpression) else { return 0 }
    return Int(asset.name[range].dropFirst(2).dropLast()) ?? 0
  }

  var betaNumber: Int? {
    let parts = tag.components(separatedBy: "-beta.")
    return parts.count == 2 ? Int(parts[1]) : nil
  }
}

enum UpdateState: Equatable {
  case idle
  case checking
  case upToDate(checkedAt: Date)
  case downloading(UpdateRelease, fraction: Double)
  case verifying(UpdateRelease)
  case ready(UpdateRelease, diskImage: URL)
  case installing(UpdateRelease)
  case failed(String)

  var isBusy: Bool {
    switch self {
    case .checking, .downloading, .verifying, .installing: true
    default: false
    }
  }

  var release: UpdateRelease? {
    switch self {
    case .downloading(let r, _), .verifying(let r), .ready(let r, _), .installing(let r): r
    default: nil
    }
  }
}

struct SemanticVersion: Comparable, Sendable {
  let parts: [Int]

  init?(_ raw: String) {
    let pieces = raw.split(separator: ".", omittingEmptySubsequences: false)
    guard pieces.count == 3 else { return nil }
    var parsed: [Int] = []
    for piece in pieces {
      guard !piece.isEmpty, piece.utf8.allSatisfy({ (48 ... 57).contains($0) }), let n = Int(piece) else { return nil }
      parsed.append(n)
    }
    parts = parsed
  }

  static func < (a: Self, b: Self) -> Bool { a.parts.lexicographicallyPrecedes(b.parts) }
}

enum UpdateError: LocalizedError {
  case lookupFailed(String)
  case integrity
  case badSignature
  case invalidDiskImage
  case invalidApplication
  case notWritable
  case notInApp
  case command(String)

  var errorDescription: String? {
    switch self {
    case .lookupFailed(let detail): t("Recherche impossible : \(detail)", "Could not check for updates: \(detail)")
    case .integrity: t("Le fichier téléchargé est corrompu (SHA-256 différent).", "The download is corrupted (SHA-256 mismatch).")
    case .badSignature:
      t("Signature de la mise à jour invalide : installation refusée.", "Invalid update signature: installation refused.")
    case .invalidDiskImage: t("Image disque de mise à jour invalide.", "Invalid update disk image.")
    case .invalidApplication: t("L'application téléchargée ne correspond pas à la release.", "The downloaded app does not match the release.")
    case .notWritable:
      t("Impossible de remplacer l'app ici : placez-la dans Applications.", "Cannot replace the app here: move it to Applications.")
    case .notInApp: t("L'app ne tourne pas depuis un bundle .app.", "The app is not running from an .app bundle.")
    case .command(let detail): detail
    }
  }
}

@MainActor
final class Updater: ObservableObject {
  nonisolated static let repository = "0xZKnw/metalxmr"
  nonisolated static let bundleID = "app.metalxmr.wallet"
  nonisolated static let executable = "MetalXMR"
  /// Clés publiques Ed25519 des releases (scripts/release-public-key.txt). Une signature valide
  /// sous l'une d'elles suffit : pour changer de clé, publier d'abord une version signée par
  /// l'ancienne qui contient aussi la nouvelle, puis retirer l'ancienne dans la suivante.
  nonisolated static let publicKeys = ["FT9/JbTM7VYUSVtaGNI+JwVCJt5ynfgpf4OAZvP9vTQ="]

  /// Identifiant d'équipe Apple de l'app en cours d'exécution, nil pour une signature locale
  /// (ad hoc). Quand il existe, une mise à jour doit porter le même : le bundle installé est
  /// alors authentifié lui-même, pas seulement le DMG dont il sort.
  nonisolated static let teamID: String? = {
    var code: SecCode?
    guard SecCodeCopySelf([], &code) == errSecSuccess, let code else { return nil }
    var staticCode: SecStaticCode?
    guard SecCodeCopyStaticCode(code, [], &staticCode) == errSecSuccess, let staticCode else { return nil }
    var info: CFDictionary?
    guard SecCodeCopySigningInformation(staticCode, SecCSFlags(rawValue: kSecCSSigningInformation), &info) == errSecSuccess,
      let team = (info as? [String: Any])?[kSecCodeInfoTeamIdentifier as String] as? String,
      team.count == 10, team.utf8.allSatisfy({ (48 ... 57).contains($0) || (65 ... 90).contains($0) })
    else { return nil }
    return team
  }()

  /// Exigence de signature passée à `codesign -R` pour une équipe donnée.
  nonisolated static func teamRequirement(_ team: String) -> String {
    "-R=anchor apple generic and certificate leaf[subject.OU] = \"\(team)\""
  }

  @Published private(set) var state: UpdateState = .idle
  @Published var channel: UpdateChannel {
    didSet {
      UserDefaults.standard.set(channel.rawValue, forKey: "updates.channel")
      if oldValue != channel { check() }
    }
  }

  let currentVersion: String
  let currentBuild: Int
  private var task: Task<Void, Never>?
  private var didAutoCheck = false
  private var signature: Data?

  init() {
    let info = Bundle.main.infoDictionary ?? [:]
    currentVersion = info["CFBundleShortVersionString"] as? String ?? "0.0.0"
    currentBuild = Int(info["CFBundleVersion"] as? String ?? "0") ?? 0
    channel = UpdateChannel(rawValue: UserDefaults.standard.string(forKey: "updates.channel") ?? "") ?? .stable
  }

  /// Une mise à jour est en cours de téléchargement ou prête.
  var hasUpdate: Bool { state.release != nil }

  /// Une seule vérification automatique par lancement (Tor doit être prêt).
  func startAutomaticCheck() {
    guard !didAutoCheck else { return }
    didAutoCheck = true
    check()
  }

  func check() {
    guard !state.isBusy else { return }
    task?.cancel()
    state = .checking
    let channel = channel
    let version = currentVersion
    let build = currentBuild
    task = Task { [weak self] in
      do {
        let releases = try await Self.fetchReleases()
        guard let release = try Self.select(releases, channel: channel),
          Self.isNewer(release, than: version, build: build)
        else {
          self?.state = .upToDate(checkedAt: Date())
          return
        }
        let (dmg, signature) = try await Self.downloadAndVerify(release) { fraction in
          self?.state = fraction < 1 ? .downloading(release, fraction: fraction) : .verifying(release)
        }
        self?.signature = signature
        self?.state = .ready(release, diskImage: dmg)
      } catch is CancellationError {
      } catch {
        self?.state = .failed(error.localizedDescription)
      }
    }
  }

  /// Prépare l'installation : vérifie tout une dernière fois, puis lance le script qui remplacera
  /// l'app dès qu'elle aura quitté. L'appelant doit quitter l'app juste après.
  func beginInstallation() async -> Bool {
    guard case .ready(let release, let dmg) = state, let signature else { return false }
    state = .installing(release)
    let app = Bundle.main.bundleURL
    let version = currentVersion
    let build = currentBuild
    do {
      try await Task.detached(priority: .userInitiated) {
        try Self.stageInstaller(
          diskImage: dmg, signature: signature, currentApp: app, currentVersion: version, currentBuild: build,
          release: release)
      }.value
      return true
    } catch {
      state = .failed(error.localizedDescription)
      return false
    }
  }

  // MARK: Recherche

  private struct GitHubRelease: Decodable {
    let tagName: String
    let name: String?
    let body: String?
    let htmlURL: String
    let draft: Bool
    let prerelease: Bool
    let assets: [Asset]

    struct Asset: Decodable {
      let name: String
      let browserDownloadURL: String
      let size: Int64
      let digest: String?
      enum CodingKeys: String, CodingKey {
        case name, size, digest
        case browserDownloadURL = "browser_download_url"
      }
    }

    enum CodingKeys: String, CodingKey {
      case name, body, draft, prerelease, assets
      case tagName = "tag_name"
      case htmlURL = "html_url"
    }
  }

  nonisolated private static func fetchReleases() async throws -> Data {
    do {
      let response = try await Core.call(
        "http_get", ["url": "https://api.github.com/repos/\(repository)/releases?per_page=50"])
      guard let body = response["body"] as? String else { throw UpdateError.lookupFailed("?") }
      return Data(body.utf8)
    } catch let error as UpdateError {
      throw error
    } catch {
      throw UpdateError.lookupFailed(error.localizedDescription)
    }
  }

  nonisolated static func assetPattern(_ version: String) -> String {
    "^MetalXMR-v\(NSRegularExpression.escapedPattern(for: version))-b[0-9]+-Apple-Silicon\\.dmg$"
  }

  /// Choisit la release la plus récente du canal, après des contrôles stricts (tag, URLs, noms).
  nonisolated static func select(_ data: Data, channel: UpdateChannel) throws -> UpdateRelease? {
    let payloads = try JSONDecoder().decode([GitHubRelease].self, from: data)
    let releases = payloads.compactMap { payload -> UpdateRelease? in
      guard !payload.draft, payload.tagName.hasPrefix("v") else { return nil }
      let raw = String(payload.tagName.dropFirst())
      let parts = raw.components(separatedBy: "-beta.")
      if parts.count == 1 {
        guard !payload.prerelease else { return nil }
      } else if parts.count == 2 {
        guard channel == .beta, payload.prerelease, let n = Int(parts[1]), n > 0, !parts[1].hasPrefix("0") else {
          return nil
        }
      } else {
        return nil
      }
      let version = parts[0]
      guard SemanticVersion(version) != nil, let page = URL(string: payload.htmlURL),
        trusted(payload.htmlURL, path: "/\(repository)/releases/tag/\(payload.tagName)")
      else { return nil }

      let dmgs = payload.assets.filter {
        $0.name.range(of: assetPattern(raw), options: .regularExpression) != nil && $0.size > 0
          && $0.size <= 500_000_000 && validDigest($0.digest)
          && trusted($0.browserDownloadURL, path: "/\(repository)/releases/download/\(payload.tagName)/\($0.name)")
      }
      guard let dmg = dmgs.max(by: { $0.name.localizedStandardCompare($1.name) == .orderedAscending }),
        let sig = payload.assets.first(where: {
          $0.name == dmg.name + ".sig" && $0.size > 0 && $0.size <= 1024
            && trusted($0.browserDownloadURL, path: "/\(repository)/releases/download/\(payload.tagName)/\($0.name)")
        })
      else { return nil }
      return UpdateRelease(
        version: version, tag: payload.tagName, title: payload.name ?? payload.tagName, notes: payload.body ?? "",
        pageURL: page,
        asset: UpdateAsset(name: dmg.name, url: dmg.browserDownloadURL, size: dmg.size, digest: dmg.digest!),
        signature: UpdateAsset(name: sig.name, url: sig.browserDownloadURL, size: sig.size, digest: sig.digest ?? ""))
    }
    return releases.max {
      let a = SemanticVersion($0.version)!, b = SemanticVersion($1.version)!
      if a != b { return a < b }
      if $0.build != $1.build { return $0.build < $1.build }
      switch ($0.betaNumber, $1.betaNumber) {
      case let (.some(x), .some(y)): return x < y
      case (.some, .none): return true
      default: return false
      }
    }
  }

  nonisolated static func isNewer(_ release: UpdateRelease, than version: String, build: Int) -> Bool {
    guard let latest = SemanticVersion(release.version), let current = SemanticVersion(version) else { return false }
    return latest > current || (latest == current && release.build > build)
  }

  nonisolated static func trusted(_ raw: String, path: String) -> Bool {
    guard let url = URL(string: raw) else { return false }
    return url.scheme == "https" && url.host == "github.com" && url.port == nil && url.user == nil
      && url.password == nil && url.query == nil && url.fragment == nil && url.path == path
  }

  nonisolated static func validDigest(_ digest: String?) -> Bool {
    guard let digest, digest.hasPrefix("sha256:"), digest.count == 71 else { return false }
    return digest.dropFirst(7).utf8.allSatisfy { (48 ... 57).contains($0) || (97 ... 102).contains($0) || (65 ... 70).contains($0) }
  }

  // MARK: Téléchargement et vérification

  nonisolated static var cacheRoot: URL {
    FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask)[0].appendingPathComponent(bundleID)
  }

  nonisolated private static func downloadAndVerify(
    _ release: UpdateRelease, progress: @escaping @MainActor (Double) -> Void
  ) async throws -> (URL, Data) {
    let root = cacheRoot.appendingPathComponent("Updates")
    try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
    let destination = root.appendingPathComponent(release.asset.name)

    // Signature d'abord (quelques octets) : inutile de télécharger un DMG non signé.
    let sigResponse = try await Core.call(
      "http_get", ["url": release.signature.url, "accept": "application/octet-stream"])
    guard let sigText = sigResponse["body"] as? String,
      let signature = Data(base64Encoded: sigText.trimmingCharacters(in: .whitespacesAndNewlines)), signature.count == 64
    else { throw UpdateError.badSignature }

    if FileManager.default.fileExists(atPath: destination.path),
      (try? verify(file: destination, release: release, signature: signature)) == true
    {
      prune(root, keeping: destination)
      return (destination, signature)
    }

    let staged = root.appendingPathComponent(UUID().uuidString + ".download")
    defer { try? FileManager.default.removeItem(at: staged) }
    let total = Double(release.asset.size)
    let poller = Task {
      while !Task.isCancelled {
        if let received = try? await Core.call("download_progress")["received"] as? Double {
          await progress(min(0.99, received / total))
        }
        try? await Task.sleep(for: .milliseconds(300))
      }
    }
    defer { poller.cancel() }
    try await Core.call("download", ["url": release.asset.url, "dest": staged.path, "size": release.asset.size])
    poller.cancel()
    await progress(1)

    guard try verify(file: staged, release: release, signature: signature) else { throw UpdateError.integrity }
    try? FileManager.default.removeItem(at: destination)
    try FileManager.default.moveItem(at: staged, to: destination)
    prune(root, keeping: destination)
    return (destination, signature)
  }

  /// Taille, SHA-256 annoncé par GitHub, puis signature Ed25519 de (nom, SHA-256).
  nonisolated static func verify(file: URL, release: UpdateRelease, signature: Data) throws -> Bool {
    let values = try file.resourceValues(forKeys: [.fileSizeKey, .isRegularFileKey, .isSymbolicLinkKey])
    guard values.isRegularFile == true, values.isSymbolicLink != true, Int64(values.fileSize ?? -1) == release.asset.size
    else { return false }
    let hash = try sha256(file)
    guard hash == release.asset.digest.dropFirst(7).lowercased() else { throw UpdateError.integrity }
    let message = Data("MetalXMR update v1\n\(release.asset.name)\n\(hash)".utf8)
    let signed = publicKeys.contains { encoded in
      guard let keyData = Data(base64Encoded: encoded),
        let key = try? Curve25519.Signing.PublicKey(rawRepresentation: keyData)
      else { return false }
      return key.isValidSignature(signature, for: message)
    }
    guard signed else { throw UpdateError.badSignature }
    return true
  }

  nonisolated static func sha256(_ url: URL) throws -> String {
    let handle = try FileHandle(forReadingFrom: url)
    defer { try? handle.close() }
    var hasher = SHA256()
    while let data = try handle.read(upToCount: 4 << 20), !data.isEmpty { hasher.update(data: data) }
    return hasher.finalize().map { String(format: "%02x", $0) }.joined()
  }

  /// Supprime les anciens DMG téléchargés (fichiers ordinaires uniquement).
  nonisolated private static func prune(_ root: URL, keeping kept: URL) {
    let family = #"^MetalXMR-v[0-9]+\.[0-9]+\.[0-9]+(-beta\.[1-9][0-9]*)?-b[0-9]+-Apple-Silicon\.dmg$"#
    guard let entries = try? FileManager.default.contentsOfDirectory(at: root, includingPropertiesForKeys: nil) else {
      return
    }
    for entry in entries where entry.lastPathComponent != kept.lastPathComponent {
      guard entry.lastPathComponent.range(of: family, options: .regularExpression) != nil,
        (try? entry.resourceValues(forKeys: [.isRegularFileKey]).isRegularFile) == true
      else { continue }
      _ = Darwin.unlink(entry.path)
    }
  }

  // MARK: Installation

  nonisolated private static func stageInstaller(
    diskImage: URL, signature: Data, currentApp: URL, currentVersion: String, currentBuild: Int, release: UpdateRelease
  ) throws {
    guard currentApp.pathExtension == "app" else { throw UpdateError.notInApp }
    let parent = currentApp.deletingLastPathComponent()
    guard FileManager.default.isWritableFile(atPath: parent.path),
      try currentApp.resourceValues(forKeys: [.volumeIsReadOnlyKey]).volumeIsReadOnly != true
    else { throw UpdateError.notWritable }

    guard try verify(file: diskImage, release: release, signature: signature) else { throw UpdateError.integrity }
    let mount = try mount(diskImage)
    var detach = true
    defer { if detach { _ = try? run("/usr/bin/hdiutil", ["detach", mount.path, "-quiet"]) } }

    let source = mount.appendingPathComponent("MetalXMR.app")
    guard FileManager.default.fileExists(atPath: source.path) else { throw UpdateError.invalidDiskImage }
    try validate(app: source, currentVersion: currentVersion, currentBuild: currentBuild, release: release)

    let helperRoot = cacheRoot.appendingPathComponent("Installers")
    try FileManager.default.createDirectory(at: helperRoot, withIntermediateDirectories: true)
    let logRoot = FileManager.default.urls(for: .libraryDirectory, in: .userDomainMask)[0]
      .appendingPathComponent("Logs/MetalXMR")
    try FileManager.default.createDirectory(at: logRoot, withIntermediateDirectories: true)
    let helper = helperRoot.appendingPathComponent("install-\(UUID().uuidString).zsh")
    try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: helperRoot.path)
    // Créé d'emblée en 0700 (jamais lisible ni modifiable par un autre compte, même un instant).
    guard FileManager.default.createFile(
      atPath: helper.path, contents: Data(installerScript.utf8), attributes: [.posixPermissions: 0o700])
    else { throw UpdateError.command(helper.path) }
    _ = try run("/bin/zsh", ["-f", "-n", helper.path])

    // `-f` : zsh ne lit aucun fichier de démarrage (~/.zshenv…), qui pourrait modifier le script.
    try spawnDetached([
      "/bin/zsh", "-f", helper.path, String(ProcessInfo.processInfo.processIdentifier), source.path, currentApp.path,
      mount.path, logRoot.appendingPathComponent("updater.log").path, release.version, String(release.build),
      teamID ?? "",
    ])
    detach = false
  }

  nonisolated private static func validate(app: URL, currentVersion: String, currentBuild: Int, release: UpdateRelease)
    throws
  {
    _ = try run("/usr/bin/codesign", ["--verify", "--deep", "--strict", app.path])
    if let teamID {
      _ = try run("/usr/bin/codesign", ["--verify", "--deep", "--strict", teamRequirement(teamID), app.path])
    }
    let data = try Data(contentsOf: app.appendingPathComponent("Contents/Info.plist"))
    guard let info = try PropertyListSerialization.propertyList(from: data, format: nil) as? [String: Any],
      info["CFBundleIdentifier"] as? String == bundleID,
      let version = info["CFBundleShortVersionString"] as? String, version == release.version,
      let build = Int(info["CFBundleVersion"] as? String ?? ""), build == release.build,
      let incoming = SemanticVersion(version), let current = SemanticVersion(currentVersion),
      incoming > current || (incoming == current && build > currentBuild),
      let minimum = info["LSMinimumSystemVersion"] as? String,
      let required = SemanticVersion(minimum.split(separator: ".").count == 2 ? minimum + ".0" : minimum)
    else { throw UpdateError.invalidApplication }
    let os = ProcessInfo.processInfo.operatingSystemVersion
    guard [os.majorVersion, os.minorVersion, os.patchVersion].lexicographicallyPrecedes(required.parts) == false else {
      throw UpdateError.invalidApplication
    }
    _ = try run("/usr/bin/lipo", [app.appendingPathComponent("Contents/MacOS/\(executable)").path, "-verify_arch", "arm64"])
  }

  nonisolated private static func mount(_ image: URL) throws -> URL {
    let data = try run("/usr/bin/hdiutil", ["attach", "-nobrowse", "-readonly", "-noautoopen", "-plist", image.path])
    guard let plist = try PropertyListSerialization.propertyList(from: data, format: nil) as? [String: Any],
      let entities = plist["system-entities"] as? [[String: Any]],
      let path = entities.compactMap({ $0["mount-point"] as? String }).first
    else { throw UpdateError.invalidDiskImage }
    return URL(fileURLWithPath: path, isDirectory: true)
  }

  @discardableResult
  nonisolated static func run(_ executable: String, _ arguments: [String]) throws -> Data {
    let process = Process()
    process.executableURL = URL(fileURLWithPath: executable)
    process.arguments = arguments
    let out = Pipe()
    let err = Pipe()
    process.standardOutput = out
    process.standardError = err
    try process.run()
    let data = out.fileHandleForReading.readDataToEndOfFile()
    let errors = err.fileHandleForReading.readDataToEndOfFile()
    process.waitUntilExit()
    guard process.terminationStatus == 0 else {
      let message = String(data: errors, encoding: .utf8)?.trimmingCharacters(in: .whitespacesAndNewlines)
      throw UpdateError.command(message.flatMap { $0.isEmpty ? nil : $0 } ?? executable)
    }
    return data
  }

  nonisolated private static func spawnDetached(_ arguments: [String]) throws {
    var pid: pid_t = 0
    var argv = arguments.map { strdup($0) }
    argv.append(nil)
    defer { for p in argv where p != nil { free(p) } }
    let result = arguments[0].withCString { path in
      argv.withUnsafeMutableBufferPointer { posix_spawn(&pid, path, nil, nil, $0.baseAddress!, environ) }
    }
    guard result == 0 else { throw UpdateError.command(String(cString: strerror(result))) }
  }

  /// Script d'installation (même principe que MLXL3) : attend la fermeture de l'app, copie et
  /// revérifie la nouvelle version, échange les bundles en gardant une sauvegarde, relance.
  /// En cas d'échec pendant l'échange, l'ancienne version est remise en place.
  nonisolated static let installerScript = #"""
    #!/bin/zsh
    set -u
    parent_pid="$1"
    source_app="$2"
    destination_app="$3"
    mount_path="$4"
    log_path="$5"
    expected_version="$6"
    expected_build="$7"
    expected_team="${8:-}"
    backup_app="${destination_app}.metalxmr-backup"
    staged_app="${destination_app}.metalxmr-stage-${$}"
    replacing=0
    cleanup() {
        local exit_code="$?"
        if (( replacing )); then
            /bin/rm -rf "$destination_app"
            [[ ! -e "$backup_app" ]] || /bin/mv "$backup_app" "$destination_app"
        fi
        # Quel que soit l'échec, l'utilisateur retrouve une app ouverte (l'ancienne version).
        if [[ "$exit_code" != 0 && "$exit_code" != 22 && -e "$destination_app" ]]; then
            /usr/bin/open -n "$destination_app" >/dev/null 2>&1 || true
        fi
        /bin/rm -rf "$staged_app"
        /usr/bin/hdiutil detach "$mount_path" -quiet >/dev/null 2>&1 || true
        return "$exit_code"
    }
    trap cleanup EXIT
    trap 'exit 23' HUP INT TERM

    exec >> "$log_path" 2>&1
    echo "[$(/bin/date -u +%Y-%m-%dT%H:%M:%SZ)] update start -> $expected_version ($expected_build)"

    parent_is_alive() {
        local state
        state="$(/bin/ps -o stat= -p "$parent_pid" 2>/dev/null | /usr/bin/tr -d ' ')"
        [[ -n "$state" && "$state" != Z* ]]
    }
    for _ in {1..300}; do
        parent_is_alive || break
        /bin/sleep 0.1
    done
    if parent_is_alive; then
        echo "parent process did not terminate"
        exit 22
    fi

    /usr/bin/ditto "$source_app" "$staged_app" || exit 21
    /usr/bin/codesign --verify --deep --strict "$staged_app" || exit 24
    if [[ -n "$expected_team" ]]; then
        /usr/bin/codesign --verify --deep --strict -R="anchor apple generic and certificate leaf[subject.OU] = \"$expected_team\"" "$staged_app" || exit 24
    fi
    /usr/bin/lipo "$staged_app/Contents/MacOS/MetalXMR" -verify_arch arm64 || exit 24
    [[ "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$staged_app/Contents/Info.plist")" == "app.metalxmr.wallet" ]] || exit 24
    [[ "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$staged_app/Contents/Info.plist")" == "$expected_version" ]] || exit 24
    [[ "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleVersion' "$staged_app/Contents/Info.plist")" == "$expected_build" ]] || exit 24

    if [[ -e "$backup_app" ]]; then
        /bin/mv "$backup_app" "${backup_app}.previous-${$}" || exit 20
    fi
    if [[ -e "$destination_app" ]]; then
        /bin/mv "$destination_app" "$backup_app" || exit 20
        replacing=1
    fi
    /bin/mv "$staged_app" "$destination_app" || exit 21
    /usr/bin/open -n "$destination_app" || exit 25
    replacing=0
    echo "new application installed; previous application retained"
    /bin/rm -rf "${backup_app}.previous-${$}"
    /bin/rm -f "$0"
    """#
}
