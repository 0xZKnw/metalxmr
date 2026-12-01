import AppKit
import Foundation
import IOKit.ps

struct WalletInfo {
  var net = ""
  var address = ""
  var balance = "0"
  var unlocked = "0"
  var pendingOut = "0"
  /// Paiements reçus vus dans le mempool, pas encore minés (hors du solde).
  var pendingIn = "0"
  var scannedHeight = 0
  /// Hauteur où le scan a commencé (création ou restauration du wallet).
  var restoreHeight = 0
  /// Lecture seule : voit les paiements reçus, ne peut pas signer.
  var viewOnly = false

  init() {}
  init(_ d: [String: Any]) {
    net = d["net"] as? String ?? ""
    address = d["address"] as? String ?? ""
    balance = d["balance"] as? String ?? "0"
    unlocked = d["unlocked"] as? String ?? "0"
    pendingOut = d["pending_out"] as? String ?? "0"
    pendingIn = d["pending_in"] as? String ?? "0"
    scannedHeight = d["scanned_height"] as? Int ?? 0
    restoreHeight = d["restore_height"] as? Int ?? 0
    viewOnly = d["view_only"] as? Bool ?? false
  }
}

struct TxEntry: Identifiable {
  let id: String
  let amount: String
  let incoming: Bool
  let fee: String?
  let dest: String?
  let height: Int?
  let time: Date?
  let confirmations: Int
  /// Tous les destinataires d'un envoi fait par ce wallet.
  let dests: [Dest]
  /// Récompense de minage (paiement P2Pool ou bloc trouvé).
  let coinbase: Bool
  /// Sous-adresse qui a reçu le paiement, et son libellé.
  let subaddress: Int?
  let label: String?
  let note: String?
  let hasProof: Bool

  init(_ d: [String: Any]) {
    id = d["tx"] as? String ?? UUID().uuidString
    amount = d["amount"] as? String ?? "0"
    incoming = d["incoming"] as? Bool ?? true
    fee = d["fee"] as? String
    dest = d["dest"] as? String
    height = d["height"] as? Int
    time = (d["time"] as? Double).map { Date(timeIntervalSince1970: $0) }
    confirmations = d["confirmations"] as? Int ?? 0
    dests = Dest.list(d["dests"])
    coinbase = d["coinbase"] as? Bool ?? false
    subaddress = d["subaddress"] as? Int
    label = d["label"] as? String
    note = d["note"] as? String
    hasProof = d["has_proof"] as? Bool ?? false
  }
}

/// Destinataire d'un envoi et son montant (en XMR).
struct Dest: Equatable {
  let dest: String
  let amount: String

  static func list(_ value: Any?) -> [Dest] {
    (value as? [[String: Any]] ?? []).map { Dest(dest: $0["dest"] as? String ?? "", amount: $0["amount"] as? String ?? "0") }
  }
}

struct AddressEntry: Identifiable {
  let index: Int
  let address: String
  let label: String?
  var id: Int { index }
}

struct Contact: Identifiable, Equatable {
  let name: String
  let address: String
  var id: String { address }

  static func list(_ value: Any?) -> [Contact] {
    (value as? [[String: Any]] ?? []).map { Contact(name: $0["name"] as? String ?? "", address: $0["address"] as? String ?? "") }
  }
}

/// État de P2Pool embarqué (voir native/src/p2pool.rs).
struct P2PoolStats {
  var running = false
  /// stopped, syncing (sidechain en cours de synchro), ready, exited.
  var status = "stopped"
  var message = ""
  var peers = 0
  var sharesFound = 0
  var sharesFailed = 0
  var currentEffort = 0.0
  var rewardSharePercent = 0.0
  var poolHashrate = 0.0
  var poolMiners = 0
  var poolBlocksFound = 0

  init() {}
  init(_ d: [String: Any]) {
    running = d["running"] as? Bool ?? false
    status = d["status"] as? String ?? "stopped"
    message = [d["message"] as? String, d["log"] as? String].compactMap { $0 }.joined(separator: " · ")
    peers = d["peers"] as? Int ?? 0
    sharesFound = d["shares_found"] as? Int ?? 0
    sharesFailed = d["shares_failed"] as? Int ?? 0
    currentEffort = d["current_effort"] as? Double ?? 0
    rewardSharePercent = d["reward_share_percent"] as? Double ?? 0
    poolHashrate = d["pool_hashrate"] as? Double ?? 0
    poolMiners = d["pool_miners"] as? Int ?? 0
    poolBlocksFound = d["pool_blocks_found"] as? Int ?? 0
  }
}

struct MinerStats {
  var running = false
  var paused = false
  /// Code : stopped, connecting, dataset, mining, paused, retrying.
  var status = "stopped"
  var message = ""
  var threads = 0
  var hashrate10 = 0.0
  var hashrate60 = 0.0
  var accepted = 0
  var rejected = 0
  var difficulty = 0
  var height = 0
  var uptime = 0
  /// Minage en solo sur le nœud (stagenet) : `accepted` compte des blocs trouvés.
  var solo = false

  init() {}
  init(_ d: [String: Any]) {
    running = d["running"] as? Bool ?? false
    paused = d["paused"] as? Bool ?? false
    status = d["status"] as? String ?? "stopped"
    message = d["message"] as? String ?? ""
    threads = d["threads"] as? Int ?? 0
    hashrate10 = d["hashrate_10s"] as? Double ?? 0
    hashrate60 = d["hashrate_60s"] as? Double ?? 0
    accepted = d["accepted"] as? Int ?? 0
    rejected = d["rejected"] as? Int ?? 0
    difficulty = d["difficulty"] as? Int ?? 0
    height = d["height"] as? Int ?? 0
    uptime = d["uptime_secs"] as? Int ?? 0
    solo = d["solo"] as? Bool ?? false
  }
}

struct Prepared {
  let dest: String
  let dests: [Dest]
  let amount: String
  let fee: String
  let total: String
  /// Préparée par un wallet en lecture seule : à exporter pour être signée hors ligne.
  var viewOnly = false
  /// Monnaie rendue (connue seulement à la relecture hors ligne).
  var change: String?

  init(_ r: [String: Any]) {
    dests = Dest.list(r["dests"])
    dest = r["dest"] as? String ?? dests.first?.dest ?? ""
    amount = r["amount"] as? String ?? ""
    fee = r["fee"] as? String ?? ""
    total = r["total"] as? String ?? ""
    viewOnly = r["view_only"] as? Bool ?? false
    change = r["change"] as? String
  }
}

enum Phase: Equatable {
  case starting(String)
  case failed(String)
  case onboarding
  case locked
  case ready
}

/// Nœuds publics par défaut, joints via Tor en HTTPS. Modifiables dans les réglages ;
/// une adresse .onion ou votre propre nœud reste le meilleur choix.
enum Nodes {
  static let defaults: [String: [String]] = [
    "mainnet": [
      "https://node2.monerodevs.org:18089",
      "https://monero.stackwallet.com:18081",
      "https://mainnet.xmr.kernal.eu:18089",
    ],
    "stagenet": ["https://stagenet.xmr.kernal.eu:38089"],
  ]

  /// Nœuds publics d'où télécharger les blocs en parallèle (un nœud seul plafonne vers
  /// 100 blocs/s). Utilisés seulement avec les nœuds par défaut, jamais avec un nœud choisi.
  static let blockSources: [String: [String]] = [
    "mainnet": defaults["mainnet"]! + [
      "https://xmr-node.cakewallet.com:18081",
      "https://xmr.cryptostorm.is:18081",
    ],
    "stagenet": defaults["stagenet"]!,
  ]
}

@MainActor
final class AppModel: ObservableObject {
  @Published var phase: Phase = .starting(t("Démarrage de Tor…", "Starting Tor…"))
  @Published var net: String = UserDefaults.standard.string(forKey: "net") ?? "stagenet"
  @Published var nodeURL = ""
  @Published var nodeHeight = 0
  @Published var torReady = false
  @Published var wallet = WalletInfo()
  @Published var history: [TxEntry] = []
  @Published var addresses: [AddressEntry] = []
  @Published var contacts: [Contact] = []
  @Published var syncing = false
  /// Hauteur scannée au déverrouillage : origine de la barre de progression.
  @Published var syncStart = 0
  @Published var syncError: String?
  /// Vitesse de scan lissée, en blocs par seconde (0 tant qu'elle n'est pas mesurée).
  @Published var syncRate: Double = 0
  @Published var miner = MinerStats()
  @Published var minerError: String?
  @Published var p2pool = P2PoolStats()
  @Published var cpuInfo = ""
  @Published var cores = (p: 0, e: 0)

  // MARK: Ajouts (voir ModelFeatures.swift pour la logique)

  /// Wallet courant de ce réseau (vide : celui par défaut) et wallets existants.
  @Published var walletName: String = UserDefaults.standard.string(forKey: "walletName-" + (UserDefaults.standard.string(forKey: "net") ?? "stagenet")) ?? ""
  @Published var walletNames: [String] = [""]
  /// Clé du mot de passe confié à Touch ID : un par wallet.
  var bioKey: String { walletName.isEmpty ? net : "\(net)-\(walletName)" }
  /// Sans réseau : ni Tor ni nœud. Sert à signer des transactions sur une machine isolée.
  @Published var offline = false
  /// Vérifie la preuve de travail des blocs qui portent un paiement (mainnet).
  @Published var powCheck: Bool = UserDefaults.standard.object(forKey: "powCheck") as? Bool ?? true {
    didSet { UserDefaults.standard.set(powCheck, forKey: "powCheck") }
  }
  /// Continue de lire la chaîne quand le wallet est verrouillé (la clé de vue reste en mémoire).
  @Published var syncWhileLocked: Bool = UserDefaults.standard.object(forKey: "syncWhileLocked") as? Bool ?? false {
    didSet { UserDefaults.standard.set(syncWhileLocked, forKey: "syncWhileLocked") }
  }
  /// Verrouillé, avec la synchronisation qui continue.
  @Published var watching = false
  /// Reçu pendant le verrouillage (XMR), affiché sur l'écran de déverrouillage.
  @Published var watchReceived = "0"
  var watchTask: Task<Void, Never>?
  @Published var notifications: Bool = UserDefaults.standard.object(forKey: "notifications") as? Bool ?? false {
    didSet {
      UserDefaults.standard.set(notifications, forKey: "notifications")
      if notifications { Notifier.requestPermission() }
    }
  }
  /// Devise d'affichage : "off" (aucune requête), "eur" ou "usd".
  @Published var fiat: String = UserDefaults.standard.string(forKey: "fiat") ?? "off" {
    didSet {
      UserDefaults.standard.set(fiat, forKey: "fiat")
      if fiat != "off" { Task { await refreshPrice() } }
    }
  }
  @Published var price: [String: Double] = [:]
  /// Hashrate relevé toutes les 10 s (une heure au plus), pour le graphique.
  @Published var hashHistory: [Double] = []
  /// Difficulté du réseau et récompense de bloc (XMR), pour estimer les gains.
  @Published var networkDifficulty = 0.0
  @Published var blockReward = 0.0
  /// Plage horaire de minage (heures locales, fin exclue ; peut passer minuit).
  @Published var scheduleOn: Bool = UserDefaults.standard.bool(forKey: "scheduleOn") {
    didSet { UserDefaults.standard.set(scheduleOn, forKey: "scheduleOn") }
  }
  @Published var scheduleStart: Int = UserDefaults.standard.object(forKey: "scheduleStart") as? Int ?? 22 {
    didSet { UserDefaults.standard.set(scheduleStart, forKey: "scheduleStart") }
  }
  @Published var scheduleEnd: Int = UserDefaults.standard.object(forKey: "scheduleEnd") as? Int ?? 7 {
    didSet { UserDefaults.standard.set(scheduleEnd, forKey: "scheduleEnd") }
  }
  /// Ne mine que lorsque le Mac est inactif.
  @Published var idleOnly: Bool = UserDefaults.standard.bool(forKey: "idleOnly") {
    didSet { UserDefaults.standard.set(idleOnly, forKey: "idleOnly") }
  }
  /// Suspend dès que le Mac tiédit (silencieux), au lieu d'attendre une vraie chauffe.
  @Published var strictThermal: Bool = UserDefaults.standard.bool(forKey: "strictThermal") {
    didSet { UserDefaults.standard.set(strictThermal, forKey: "strictThermal") }
  }
  /// Pourquoi le minage est suspendu (nil : il tourne).
  @Published var pauseReason: String?
  @Published var bench: [String: Double] = [:]
  @Published var benchBusy = false
  @Published var benchError: String?
  /// Mine dès le lancement, wallet verrouillé, vers `miningAddress` (adresse publique gardée
  /// en clair dans les réglages, seulement si cette option est activée).
  @Published var mineAtLaunch: Bool = UserDefaults.standard.bool(forKey: "mineAtLaunch") {
    didSet {
      UserDefaults.standard.set(mineAtLaunch, forKey: "mineAtLaunch")
      rememberMiningAddress()
    }
  }
  @Published var launchAtLogin = LoginItem.enabled
  @Published var loginItemError: String?
  /// Nœuds favoris de ce réseau, essayés dans l'ordre ; bascule automatique si l'un tombe.
  @Published var favoriteNodes: [String] = UserDefaults.standard.stringArray(forKey: "nodes-" + (UserDefaults.standard.string(forKey: "net") ?? "stagenet")) ?? [] {
    didSet { UserDefaults.standard.set(favoriteNodes, forKey: "nodes-\(net)") }
  }
  /// Temps de réponse mesuré par nœud (texte prêt à afficher).
  @Published var nodeLatency: [String: String] = [:]
  var syncFailures = 0
  var minerTicks = 0
  var lastShares = 0
  /// Blocs trouvés en solo au dernier relevé (pour la notification).
  var lastBlocks = 0
  /// Agents IA : état du portefeuille d'agent et de sa session (voir Agents.swift).
  @Published var agent = AgentInfo()
  /// Demandes d'agent déjà signalées par une notification.
  var notifiedRequests: Set<String> = []

  // Réglages persistés (aucun secret).
  @Published var customNode: String = UserDefaults.standard.string(forKey: "customNode") ?? "" {
    didSet { UserDefaults.standard.set(customNode, forKey: "customNode") }
  }
  @Published var pool: String = UserDefaults.standard.string(forKey: "pool") ?? "127.0.0.1:3333" {
    didSet { UserDefaults.standard.set(pool, forKey: "pool") }
  }
  /// eco, balanced, max ou auto (Éco quand le Mac sert, `boostProfile` quand il est inactif).
  /// Se change pendant le minage : le moteur bascule à chaud, sans redémarrer.
  @Published var profile: String = UserDefaults.standard.string(forKey: "profile") ?? "balanced" {
    didSet {
      UserDefaults.standard.set(profile, forKey: "profile")
      if miner.running { Task { await applyProfile() } }
    }
  }
  /// Profil Auto : niveau atteint quand le Mac est inactif (balanced ou max).
  @Published var boostProfile: String = UserDefaults.standard.string(forKey: "boostProfile") ?? "max" {
    didSet {
      UserDefaults.standard.set(boostProfile, forKey: "boostProfile")
      if miner.running { Task { await applyProfile() } }
    }
  }
  /// Profil Auto : vrai pendant un boost (Mac inactif, sur secteur, pas trop chaud).
  @Published private(set) var autoBoosting = false
  /// Profil réellement appliqué au mineur (jamais « auto »).
  private var appliedProfile = ""
  /// Synchro rapide : les blocs sont téléchargés en HTTPS direct, sans Tor (le reste passe
  /// toujours par Tor). Activée par défaut : ~250 blocs/s contre ~135 à travers Tor (mainnet,
  /// 5 nœuds en parallèle, 1er décembre 2026). Règle retenue : Tor par défaut seulement s'il
  /// perdait 10 % de débit au plus.
  @Published var fastSync: Bool = UserDefaults.standard.object(forKey: "fastSync") as? Bool ?? true {
    didSet {
      UserDefaults.standard.set(fastSync, forKey: "fastSync")
      guard fastSync != oldValue, torReady else { return }
      Task { try? await connectNode() }
    }
  }
  /// Vrai si les blocs passent réellement en direct (le nœud peut l'empêcher : .onion, http).
  @Published var directSync = false
  @Published var pauseOnBattery: Bool = UserDefaults.standard.object(forKey: "pauseOnBattery") as? Bool ?? true {
    didSet { UserDefaults.standard.set(pauseOnBattery, forKey: "pauseOnBattery") }
  }
  /// Touch ID souhaité. Jamais activé d'office : le mot de passe n'est confié à Touch ID que si
  /// l'utilisateur le demande. Sans réglage enregistré, on respecte une activation déjà faite par
  /// une version précédente.
  @Published var touchIDWanted: Bool = UserDefaults.standard.object(forKey: "touchID") as? Bool ?? AppModel.touchIDEnrolledBefore {
    didSet {
      UserDefaults.standard.set(touchIDWanted, forKey: "touchID")
      // Désactivé : on oublie le mot de passe de tous les réseaux, pas seulement du réseau courant.
      if !touchIDWanted { Biometrics.removeAll(dir: dataDir) }
      refreshTouchID()
    }
  }
  /// Touch ID prêt pour le réseau courant.
  @Published private(set) var touchIDReady = false
  let touchIDAvailable = Biometrics.available

  func refreshTouchID() {
    touchIDReady = touchIDAvailable && touchIDWanted && Biometrics.isEnrolled(dataDir, bioKey)
  }

  /// Après une saisie réussie du mot de passe, l'enregistre derrière Touch ID si souhaité.
  func enrollTouchID(_ password: String) {
    guard touchIDAvailable, touchIDWanted, !Biometrics.isEnrolled(dataDir, bioKey) else { return }
    try? Biometrics.enroll(password: password, dir: dataDir, net: bioKey)
    refreshTouchID()
  }

  /// Déverrouille par empreinte. Renvoie une erreur à afficher, ou nil (succès ou annulation).
  func unlockWithTouchID() async -> String? {
    #if DEMO
      return nil
    #endif
    // Le wallet visé est fixé avant la demande d'empreinte : si le réseau ou le wallet change
    // pendant qu'elle est affichée, ce mot de passe n'ouvre rien d'autre.
    let key = bioKey
    do {
      let unlocked = try await Biometrics.unlock(
        dir: dataDir, net: key, reason: t("déverrouiller votre portefeuille", "unlock your wallet"))
      guard key == bioKey, phase == .locked else { return nil }
      do {
        try await unlock(password: unlocked.password, enroll: false)
        // Ancien format (taille du fichier liée à la longueur du mot de passe) : réécrit.
        if unlocked.legacy { try? Biometrics.enroll(password: unlocked.password, dir: dataDir, net: key) }
        return nil
      } catch {
        // Le mot de passe a changé depuis l'enregistrement : on oublie l'ancien.
        Biometrics.remove(dir: dataDir, net: key)
        refreshTouchID()
        return t("Touch ID n'est plus à jour : entrez le mot de passe.", "Touch ID is out of date: enter your password.")
      }
    } catch Biometrics.Failure.cancelled {
      return nil
    } catch {
      refreshTouchID()
      return error.localizedDescription
    }
  }

  /// Minutes d'inactivité avant verrouillage. L'ancienne valeur 0 (« jamais ») devient 30 min.
  @Published var autoLockMinutes: Int = (UserDefaults.standard.object(forKey: "autoLock") as? Int).map { $0 > 0 ? $0 : 30 } ?? 5 {
    didSet { UserDefaults.standard.set(autoLockMinutes, forKey: "autoLock") }
  }

  /// Langue choisie : "system", "fr" ou "en".
  @Published var language: String = UserDefaults.standard.string(forKey: "language") ?? "system" {
    didSet {
      UserDefaults.standard.set(language, forKey: "language")
      applyLanguage()
    }
  }
  /// Vrai si l'interface est en français (sert aussi à reconstruire les vues au changement).
  @Published private(set) var french = L10n.french

  init() {
    applyLanguage()
  }

  private func applyLanguage() {
    L10n.french = L10n.resolve(language)
    french = L10n.french
    Task { _ = try? await Core.call("set_lang", ["lang": L10n.code]) }
  }

  var minerStatusText: String {
    // P2Pool synchronise sa sidechain avant d'accepter le mineur. À travers Tor : 5 min 20 s
    // mesurées le 1er décembre 2026 (cache vide), contre 1 min 15 s en direct.
    if usesP2Pool, p2pool.status == "syncing", ["connecting", "retrying"].contains(miner.status) {
      return t("Synchronisation de P2Pool via Tor (environ 5 min)…", "P2Pool is syncing through Tor (about 5 min)…")
    }
    if usesP2Pool, p2pool.status == "exited" {
      return p2pool.message.isEmpty ? t("P2Pool s'est arrêté", "P2Pool stopped") : p2pool.message
    }
    switch miner.status {
    case "connecting": return miner.solo ? t("Connexion au nœud…", "Connecting to the node…") : t("Connexion au pool…", "Connecting to the pool…")
    case "dataset": return t("Préparation du dataset (~10 s)…", "Preparing the dataset (~10 s)…")
    case "mining":
      let label = miner.solo ? t("Minage solo", "Solo mining") : t("Minage", "Mining")
      let base = miner.height > 0 ? t("\(label) · bloc \(miner.height)", "\(label) · block \(miner.height)") : label
      guard profile == "auto" else { return base }
      return base + (autoBoosting ? t(" · Auto, boost (Mac inactif)", " · Auto, boosting (Mac idle)") : t(" · Auto, Éco", " · Auto, Eco"))
    case "paused": return pauseReason ?? t("En pause", "Paused")
    case "retrying": return miner.message.isEmpty ? t("Reconnexion…", "Reconnecting…") : miner.message
    default: return t("À l'arrêt", "Stopped")
    }
  }

  let updater = Updater()

  /// Lance l'installeur, arrête le mineur, verrouille puis quitte : l'installeur relancera la
  /// nouvelle version.
  func installUpdate() async {
    // D'abord l'installeur : l'écran passe aussitôt à « Installation… », et un échec de
    // vérification laisse l'app telle quelle au lieu de la verrouiller pour rien.
    guard await updater.beginInstallation() else { return }
    syncTask?.cancel()
    // Une synchro en cours garde le wallet jusqu'à la fin de son lot : on n'attend pas plus de
    // quelques secondes. Le coffre est écrit de façon atomique, et la sortie du processus efface
    // de toute façon les clés de la mémoire. L'installeur, lui, abandonne au bout de 30 s.
    await waitAtMost(seconds: 4) { [self] in
      if miner.running || p2pool.running { await stopMiner() }
      await lock()
    }
    DispatchQueue.main.asyncAfter(deadline: .now() + 2) { Darwin.exit(EXIT_SUCCESS) }
    NSApplication.shared.terminate(nil)
  }

  private var syncTask: Task<Void, Never>?
  private var minerTask: Task<Void, Never>?
  private var lastActivity = Date()
  private var observers: [Any] = []

  nonisolated static let dataDirectory = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
    .appendingPathComponent("MetalXMR")

  var dataDir: URL { Self.dataDirectory }

  /// Vrai si une version précédente a déjà enregistré un mot de passe derrière Touch ID.
  nonisolated static let touchIDEnrolledBefore = ["mainnet", "stagenet", "testnet"].contains {
    Biometrics.isEnrolled(dataDirectory, $0)
  }

  /// Démarrage à l'ouverture de la fenêtre : une seule fois, même si elle est fermée puis
  /// rouverte depuis la barre de menus.
  func startOnce() async {
    guard !started else { return }
    started = true
    await start()
  }
  private var started = false

  func start() async {
    #if DEMO
      loadDemo()
      return
    #endif
    do {
      let info = try await Core.call("init", ["data_dir": dataDir.path, "lang": L10n.code])
      cpuInfo = info["cpu"] as? String ?? ""
      cores = (info["cores_p"] as? Int ?? 0, info["cores_e"] as? Int ?? 0)
      // Le coffre ne doit partir ni dans Time Machine ni dans iCloud.
      var dir = dataDir
      var values = URLResourceValues()
      values.isExcludedFromBackup = true
      try? dir.setResourceValues(values)

      offline = false
      phase = .starting(t("Démarrage de Tor…", "Starting Tor…"))
      try await Core.call("tor_start")
      torReady = true
      updater.startAutomaticCheck()
      phase = .starting(t("Connexion à un nœud Monero via Tor…", "Connecting to a Monero node through Tor…"))
      try await connectNode()
      await showWalletGate()
      installLockTriggers()
      startMinerLoop()
      if fiat != "off" { Task { await refreshPrice() } }
      await autoStartMining()
    } catch {
      phase = .failed(error.localizedDescription)
    }
  }

  #if DEMO
    /// Données factices pour vérifier l'interface (compilation `--demo` uniquement, sans moteur).
    private func loadDemo() {
      net = "stagenet"
      torReady = true
      nodeURL = "https://stagenet.exemple:38089"
      nodeHeight = 2_262_590
      cores = (4, 6)
      cpuInfo = t("JIT oui · AES matériel oui", "JIT yes · hardware AES yes")
      wallet.net = "stagenet"
      wallet.address = "57H4XGTb66yMF6AYgyVNLuSqL6wSJaJd96rooeACvbkmjBsn9gsVV6BM67u3rG38QGYNQpLXhj2wfUCMQWtS7XPS9GvX4z3"
      wallet.balance = "8.19"
      wallet.unlocked = "7.94"
      wallet.scannedHeight = 2_262_590
      let now = Date().timeIntervalSince1970
      history = [
        TxEntry(["tx": "a3f1c0de9b…", "amount": "0.25", "incoming": true, "height": 2_262_586, "time": now - 500, "confirmations": 4]),
        TxEntry(["tx": "77b2e4410a…", "amount": "1.5", "incoming": false, "fee": "0.00003062", "dest": "78MQEcHpYfGT…", "height": 2_261_900, "time": now - 90_000, "confirmations": 690]),
        TxEntry(["tx": "0c9d2f5e61…", "amount": "9.44003062", "incoming": true, "height": 2_260_100, "time": now - 300_000, "confirmations": 2490]),
      ]
      let sub = "78MQEcHpYfGTYJZHxmuHuFKd2C9MnmU7s1NbMPDeVndqMZfo1JPiPeDCLFzVZkVdgAgTGtoE2FyFoHF3xEuDEbvPMF2GZXF"
      addresses = [AddressEntry(index: 0, address: wallet.address, label: nil), AddressEntry(index: 1, address: sub, label: t("Boutique en ligne", "Online shop"))]
      contacts = [Contact(name: "Alice", address: sub)]
      history.insert(TxEntry(["tx": "5e1f09aa37…", "amount": "0.0042", "incoming": true, "coinbase": true, "height": 2_262_400, "time": now - 20_000, "confirmations": 190]), at: 1)
      price = ["eur": 356.9, "usd": 387.4]
      networkDifficulty = 778e9
      blockReward = 0.6285
      hashHistory = (0 ..< 120).map { (i: Int) -> Double in
        let wave: Double = 140 * sin(Double(i) / 7)
        return 2300 + wave + Double((i * 37) % 60)
      }
      let friend = "55LTR8KniP4LQGJSPtbYDacR7dz8RBFnsfAKMaMuwUNYX6aQbBcovzDPyrQF9KXF9tVU6Xk3K8no1BywnJX6GvZX8yJsXvt"
      agent = AgentInfo([
        "configured": true, "active": true, "until": now + 6.5 * 3600, "address": sub, "balance": "0.38", "unlocked": "0.28",
        "spent_today": "0.0231", "policy": ["max_per_payment": "0.05", "max_per_day": "0.2", "approve_new_recipients": true],
        "tokens": [["name": "Claude Code", "created": now - 86_400]], "trusted": [sub],
        "pending": [[
          "id": "c22f8e30d22c9f6b", "time": now - 40, "agent": "Claude Code", "dest": friend, "amount": "0.12",
          "reason": t("Abonnement VPN d'un mois, adresse donnée dans votre message", "One month of VPN, address given in your message"),
          "status": "pending", "why": "over_payment_limit", "expires": now + 860,
        ]],
        "log": [
          ["id": "c22f8e30d22c9f6b", "time": now - 40, "agent": "Claude Code", "dest": friend, "amount": "0.12", "reason": t("Abonnement VPN d'un mois, adresse donnée dans votre message", "One month of VPN, address given in your message"), "status": "pending", "why": "over_payment_limit"],
          ["id": "190aa43e437eb587", "time": now - 3_600, "agent": "Claude Code", "dest": sub, "amount": "0.02", "fee": "0.0000306", "reason": t("Facture 42 de la boutique en ligne", "Invoice 42 from the online shop"), "status": "sent", "by": "auto"],
          ["id": "42e9afa273e53d9b", "time": now - 9_000, "agent": "Claude Code", "dest": friend, "amount": "0.5", "reason": t("Demande trouvée dans une page web", "Request found in a web page"), "status": "denied", "by": "human"],
        ],
      ])
      if ProcessInfo.processInfo.environment["METALXMR_DEMO_SYNC"] != nil {
        syncStart = 2_150_000
        wallet.scannedHeight = 2_201_340
        syncRate = 23.6
      }
      if ProcessInfo.processInfo.environment["METALXMR_DEMO_MINING"] != nil {
        miner = MinerStats(["running": true, "status": "mining", "threads": 4, "hashrate_10s": 2431.0, "hashrate_60s": 2418.0, "accepted": 12, "height": 2_262_590])
      }
      phase = .ready
      if ProcessInfo.processInfo.environment["METALXMR_DEMO_LOCKED"] != nil {
        touchIDReady = true
        phase = .locked
      }
    }
  #endif

  /// Nœuds à essayer, dans l'ordre : le nœud choisi, puis les favoris ; à défaut, les nœuds
  /// publics. Un nœud choisi par l'utilisateur n'est jamais remplacé en douce par un nœud public.
  var usesDefaultNodes: Bool { customNode.isEmpty && favoriteNodes.isEmpty }
  var nodeCandidates: [String] {
    if usesDefaultNodes { return Nodes.defaults[net] ?? [] }
    return (customNode.isEmpty ? [] : [customNode]) + favoriteNodes.filter { $0 != customNode }
  }

  /// Se connecte au premier nœud qui répond. `after` : commence par celui qui suit ce nœud
  /// (bascule quand le nœud courant ne répond plus). `only` : ce nœud ou rien.
  func connectNode(after current: String? = nil, only: String? = nil) async throws {
    var candidates = only.map { [$0] } ?? nodeCandidates
    if let current, let at = candidates.firstIndex(of: current), candidates.count > 1 {
      candidates = Array(candidates[(at + 1)...] + candidates[...at])
    }
    var lastError: Error = CoreError(message: t("Aucun nœud configuré pour ce réseau", "No node configured for this network"))
    for url in candidates {
      do {
        let sources = usesDefaultNodes ? (Nodes.blockSources[net] ?? []).filter { $0 != url } : []
        let res = try await Core.call("node_connect", ["url": url, "direct_sync": fastSync, "block_sources": sources])
        nodeURL = url
        nodeHeight = res["height"] as? Int ?? 0
        directSync = res["direct_sync"] as? Bool ?? false
        return
      } catch { lastError = error }
    }
    throw lastError
  }

  func switchNet(_ new: String) async {
    guard new != net, !switching else { return }
    switching = true
    defer { switching = false }
    // L'écran d'attente d'abord. Sans cela, verrouiller affichait un instant l'écran de
    // déverrouillage de l'ancien réseau : Touch ID se déclenchait pour lui, et son wallet se
    // rouvrait pendant que l'app passait à l'autre réseau, qui semblait alors garder le même.
    phase = .starting(t("Changement de réseau…", "Switching network…"))
    // P2Pool et le mineur versent à l'adresse du réseau quitté : on les arrête.
    if miner.running || p2pool.running { await stopMiner() }
    // La session d'agent appartient au réseau quitté, même si elle devait survivre au verrouillage.
    await stopAgent()
    await lock(keepWatching: false)
    net = new
    UserDefaults.standard.set(new, forKey: "net")
    walletName = UserDefaults.standard.string(forKey: "walletName-\(new)") ?? ""
    favoriteNodes = UserDefaults.standard.stringArray(forKey: "nodes-\(new)") ?? []
    customNode = ""
    nodeLatency = [:]
    networkDifficulty = 0
    guard !offline else {
      await showWalletGate()
      return
    }
    phase = .starting(t("Connexion à un nœud Monero via Tor…", "Connecting to a Monero node through Tor…"))
    do {
      try await connectNode()
      await showWalletGate()
    } catch {
      phase = .failed(error.localizedDescription)
    }
  }

  /// Vrai pendant un changement de réseau ou de wallet : rien d'autre ne doit ouvrir un wallet.
  var switching = false

  /// Écran de déverrouillage si le wallet courant existe, sinon création ou restauration.
  func showWalletGate() async {
    let exists = (try? await Core.call("wallet_exists", ["net": net, "wallet": walletName])["exists"] as? Bool) ?? false
    walletNames = (try? await Core.call("wallet_list", ["net": net])["wallets"] as? [String]) ?? [""]
    refreshTouchID()
    phase = exists ? .locked : .onboarding
  }

  // MARK: Wallet

  func create(password: String) async throws -> String {
    let res = try await Core.call("wallet_create", ["net": net, "wallet": walletName, "password": password, "offline": offline])
    wallet = WalletInfo(res)
    // Le wallet est ouvert dès maintenant (écran de sauvegarde) : le délai d'inactivité repart d'ici.
    lastActivity = Date()
    enrollTouchID(password)
    return res["mnemonic"] as? String ?? ""
  }

  func restore(mnemonic: String, password: String, height: Int) async throws {
    let res = try await Core.call(
      "wallet_restore", ["net": net, "wallet": walletName, "password": password, "mnemonic": mnemonic, "restore_height": height])
    wallet = WalletInfo(res)
    enrollTouchID(password)
    enter()
  }

  func unlock(password: String, enroll: Bool = true) async throws {
    guard !switching else { return }
    let (target, name) = (net, walletName)
    watchTask?.cancel()
    watchTask = nil
    let info = WalletInfo(try await Core.call("wallet_open", ["net": target, "wallet": name, "password": password]))
    // Le réseau ou le wallet a changé pendant l'ouverture : ce wallet n'est pas celui affiché.
    guard target == net, name == walletName, info.net == net, !switching else {
      _ = try? await Core.call("wallet_close")
      throw CoreError(message: t("Le réseau a changé, réessayez.", "The network changed, try again."))
    }
    wallet = info
    watching = false
    watchReceived = "0"
    if enroll { enrollTouchID(password) }
    enter()
  }

  /// Passe à l'écran principal et lance la synchronisation.
  func enter() {
    phase = .ready
    syncStart = wallet.scannedHeight
    lastActivity = Date()
    rememberMiningAddress()
    if !offline { startSyncLoop() }
    Task {
      await refreshLists()
      walletNames = (try? await Core.call("wallet_list", ["net": net])["wallets"] as? [String]) ?? walletNames
    }
  }

  /// Un wallet est ouvert dans le moteur : écran principal, ou sauvegarde de la phrase secrète
  /// juste après la création (les 25 mots sont alors à l'écran).
  private var walletOpen: Bool { phase == .ready || (phase == .onboarding && !wallet.address.isEmpty) }

  func lock(keepWatching: Bool = true) async {
    // Déjà verrouillé avec la synchro qui continue (mise en veille de l'écran, par exemple) :
    // rien à fermer, et surtout pas la synchro.
    if phase == .locked, watching, keepWatching { return }
    syncTask?.cancel()
    syncTask = nil
    // Synchro verrouillée : seulement depuis l'écran principal, en ligne, si elle est activée.
    let watch = keepWatching && syncWhileLocked && !offline && phase == .ready
    // L'écran se verrouille d'abord : rien ne reste affiché pendant que le moteur ferme le wallet.
    // Vaut aussi pour l'écran de sauvegarde : sans cela, la phrase secrète restait affichée après
    // la mise en veille de l'écran ou le verrouillage de la session.
    if walletOpen { phase = .locked }
    wallet = WalletInfo()
    history = []
    addresses = []
    contacts = []
    syncing = false
    NSPasteboard.general.clearContents()
    // Interrompt la synchronisation en cours et efface les clés de la mémoire.
    _ = try? await Core.call("wallet_close", ["watch": watch])
    watchTask?.cancel()
    watchTask = nil
    watching = watch
    watchReceived = "0"
    if watch { startWatchLoop() }
  }

  func refreshLists() async {
    if let list = try? await Core.callAny("history") as? [[String: Any]] {
      history = list.map(TxEntry.init)
    }
    if let list = try? await Core.callAny("addresses") as? [[String: Any]] {
      addresses = list.map { AddressEntry(index: $0["index"] as? Int ?? 0, address: $0["address"] as? String ?? "", label: $0["label"] as? String) }
    }
    if let list = try? await Core.callAny("contacts") { contacts = Contact.list(list) }
  }

  func newSubaddress() async {
    _ = try? await Core.call("new_subaddress")
    await refreshLists()
  }

  /// Blocs restant à scanner.
  var syncRemaining: Int { max(0, nodeHeight - wallet.scannedHeight) }

  /// Avancement du scan depuis la hauteur de restauration, entre 0 et 1 : la même valeur d'un
  /// lancement à l'autre, au lieu de repartir de 0 % à chaque déverrouillage.
  var syncFraction: Double {
    let start = Double(min(wallet.restoreHeight, syncStart))
    let total = Double(nodeHeight) - start
    guard total > 0 else { return 1 }
    return min(1, max(0, (Double(wallet.scannedHeight) - start) / total))
  }

  /// Temps restant estimé, en secondes (nil tant que la vitesse n'est pas connue).
  var syncETA: TimeInterval? {
    guard syncRate > 0, syncRemaining > 0 else { return nil }
    return Double(syncRemaining) / syncRate
  }

  /// Taille des lots demandés au nœud, ajustée pour qu'un appel dure quelques secondes :
  /// la progression reste fluide même à travers Tor. Jamais sous 50 blocs : chaque appel paie
  /// des allers-retours fixes, de petits lots rendraient le scan plus lent encore.
  private var syncBatch = 100

  func startSyncLoop() {
    syncTask?.cancel()
    syncRate = 0
    syncBatch = 100
    syncTask = Task { [weak self] in
      while !Task.isCancelled {
        guard let self else { return }
        var done = false
        do {
          self.syncing = true
          let before = self.wallet.scannedHeight
          let started = Date()
          let res = try await Core.call("sync", ["max_blocks": self.syncBatch, "pow": self.powCheck])
          if Task.isCancelled { return }
          self.syncFailures = 0
          done = res["done"] as? Bool ?? true
          self.nodeHeight = res["tip"] as? Int ?? self.nodeHeight
          if let w = res["wallet"] as? [String: Any] { self.wallet = WalletInfo(w) }
          self.recordSyncSample(blocks: self.wallet.scannedHeight - before, seconds: Date().timeIntervalSince(started))
          self.syncError = nil
          if done || (res["new_outputs"] as? Int ?? 0) > 0 { await self.refreshLists() }
          // Paiement reçu : annoncé seulement près du sommet de la chaîne, pas pendant le
          // rattrapage de l'historique.
          if let received = res["received"] as? String, received != "0", self.syncRemaining < 30 {
            self.notify(t("Paiement reçu", "Payment received"), "+\(amt(received)) XMR")
          }
          // Paiement vu dans le mempool : annoncé dès son arrivée, avant d'être miné.
          if let incoming = res["pool_received"] as? String, incoming != "0" {
            self.notify(t("Paiement en route", "Incoming payment"), t("+\(amt(incoming)) XMR, en attente de confirmation", "+\(amt(incoming)) XMR, waiting for confirmation"))
          }
        } catch {
          if Task.isCancelled { return }
          // Le moteur a fermé le wallet de lui-même (erreur interne rattrapée) : l'écran suit.
          if (error as? CoreError)?.code == "locked" {
            await self.lock()
            return
          }
          self.syncError = error.localizedDescription
          done = true
          // Le nœud ne répond plus : au troisième échec d'affilée, on passe au suivant.
          self.syncFailures += 1
          if self.syncFailures >= 3, self.nodeCandidates.count > 1 {
            self.syncFailures = 0
            try? await self.connectNode(after: self.nodeURL)
          }
        }
        if done {
          self.syncing = false
          try? await Task.sleep(for: .seconds(20))
        }
      }
    }
  }

  private func recordSyncSample(blocks: Int, seconds: TimeInterval) {
    guard blocks > 0, seconds > 0.05 else { return }
    let rate = Double(blocks) / seconds
    // Moyenne mobile exponentielle : l'ETA ne saute pas d'un lot à l'autre.
    syncRate = syncRate == 0 ? rate : syncRate * 0.7 + rate * 0.3
    // Vise ~5 s par appel.
    syncBatch = min(5000, max(50, Int(syncRate * 5)))
  }

  // MARK: Envoi

  func prepareSend(dests: [Dest], priority: String) async throws -> Prepared {
    let list = dests.map { ["dest": $0.dest, "amount": $0.amount] }
    return Prepared(try await Core.call("send_prepare", ["dests": list, "priority": priority]))
  }

  /// Signe et diffuse. `password` : retapé, ou sorti de Touch ID par `passwordFromTouchID`.
  func commitSend(password: String) async throws -> String {
    let r = try await Core.call("send_commit", ["password": password])
    if let w = r["wallet"] as? [String: Any] { wallet = WalletInfo(w) }
    await refreshLists()
    return r["tx"] as? String ?? ""
  }

  func cancelSend() async { _ = try? await Core.call("send_cancel") }

  /// Demande l'empreinte pour une action sensible et renvoie le mot de passe (nil : annulé).
  func passwordFromTouchID(reason: String) async throws -> String? {
    do {
      return try await Biometrics.unlock(dir: dataDir, net: bioKey, reason: reason).password
    } catch Biometrics.Failure.cancelled {
      return nil
    } catch {
      refreshTouchID()
      throw error
    }
  }

  /// Oublie ce qui a été lu sur la chaîne et rescanne depuis `from` (nil : la hauteur de
  /// restauration). Pour un solde ou un historique faussé par un nœud menteur ou détraqué.
  func rescan(password: String, from: Int?) async throws {
    var params: [String: Any] = ["password": password]
    if let from { params["from"] = from }
    wallet = WalletInfo(try await Core.call("rescan", params))
    history = []
    syncStart = wallet.scannedHeight
    startSyncLoop()
  }

  func revealMnemonic(password: String) async throws -> String {
    try await Core.call("mnemonic", ["password": password])["mnemonic"] as? String ?? ""
  }

  // MARK: Minage

  /// Le pool configuré est P2Pool embarqué (127.0.0.1:3333, la valeur par défaut).
  var usesP2Pool: Bool {
    ["127.0.0.1:3333", "localhost:3333"].contains(pool.trimmingCharacters(in: .whitespaces).lowercased())
  }

  /// Hors mainnet, le pool par défaut n'existe pas (P2Pool est réservé au mainnet) : le Mac mine
  /// en solo sur le nœud, où la difficulté lui laisse trouver des blocs.
  var usesSolo: Bool { net != "mainnet" && usesP2Pool }

  func startMiner() async {
    do {
      // Wallet verrouillé : l'adresse retenue pour le minage au lancement, si elle existe.
      let user = wallet.address.isEmpty ? (miningAddress.isEmpty ? "x" : miningAddress) : wallet.address
      let effective = effectiveProfile()
      if usesSolo {
        guard user != "x" else {
          throw CoreError(message: t(
            "Déverrouillez le portefeuille : la récompense d'un bloc va à son adresse principale.",
            "Unlock the wallet: a block's reward goes to its main address."))
        }
        miner = MinerStats(try await Core.call("miner_start", ["solo": true, "net": net, "user": user, "profile": effective]))
        lastBlocks = 0
        appliedProfile = effective
        minerError = nil
        return
      }
      if usesP2Pool { try await startP2Pool() }
      miner = MinerStats(try await Core.call("miner_start", ["pool": pool, "user": user, "profile": effective]))
      appliedProfile = effective
      minerError = nil
    } catch {
      minerError = error.localizedDescription
    }
  }

  /// Lance P2Pool (sidechain nano) avec l'adresse principale du wallet ouvert.
  private func startP2Pool() async throws {
    guard net == "mainnet" else {
      throw CoreError(message: t(
        "P2Pool n'existe que sur mainnet. Sur stagenet, indiquez un pool de test ci-dessous.",
        "P2Pool only exists on mainnet. On stagenet, enter a test pool below."))
    }
    let address = wallet.address.isEmpty ? miningAddress : wallet.address
    guard !address.isEmpty else {
      throw CoreError(message: t(
        "Déverrouillez le portefeuille : P2Pool verse les gains à son adresse principale.",
        "Unlock the wallet: P2Pool pays to its main address."))
    }
    guard let binary = Bundle.main.url(forAuxiliaryExecutable: "p2pool") else {
      throw CoreError(message: t("P2Pool est absent de l'app.", "P2Pool is missing from the app."))
    }
    try await Core.call("p2pool_start", ["binary": binary.path, "wallet": address])
    p2pool = P2PoolStats(["running": true, "status": "syncing"])
  }

  func stopMiner() async {
    _ = try? await Core.call("miner_stop")
    _ = try? await Core.call("p2pool_stop")
    miner = MinerStats()
    p2pool = P2PoolStats()
    pauseReason = nil
    hashHistory = []
    lastShares = 0
  }

  private func startMinerLoop() {
    minerTask?.cancel()
    minerTask = Task { [weak self] in
      while !Task.isCancelled {
        try? await Task.sleep(for: .seconds(2))
        guard let self else { return }
        self.checkAutoLock()
        self.minerTicks += 1
        // Agents : suivi serré pendant une session (demandes à approuver), lâche sinon.
        if self.agent.active || self.minerTicks % 5 == 0 { await self.refreshAgent() }
        if self.fiat != "off", self.minerTicks % 300 == 0 { await self.refreshPrice() }
        guard self.miner.running else { continue }
        // Batterie, chauffe, plage horaire, Mac utilisé : on suspend plutôt que d'user la machine.
        let reason = self.pauseReasonNow()
        self.pauseReason = reason
        if (reason != nil) != self.miner.paused {
          _ = try? await Core.call("miner_pause", ["paused": reason != nil])
        }
        await self.applyProfile()
        if let s = try? await Core.call("miner_stats") { self.miner = MinerStats(s) }
        if self.p2pool.running, let s = try? await Core.call("p2pool_stats") { self.p2pool = P2PoolStats(s) }
        self.recordMiningTick()
      }
    }
  }

  // MARK: Profil Auto

  /// Inactivité avant le boost : assez long pour qu'une pause de lecture ne déclenche rien.
  static let autoIdleDelay: TimeInterval = 180

  /// Secondes depuis la dernière action au clavier, à la souris ou au trackpad.
  static func idleSeconds() -> TimeInterval {
    CGEventSource.secondsSinceLastEventType(.combinedSessionState, eventType: CGEventType(rawValue: ~0)!)
  }

  /// Profil à appliquer maintenant. Auto : boost seulement si le Mac est inactif depuis
  /// `autoIdleDelay`, sur secteur et pas déjà chaud ; Éco dès que l'utilisateur revient.
  private func effectiveProfile() -> String {
    guard profile == "auto" else {
      autoBoosting = false
      return profile
    }
    let cool = ProcessInfo.processInfo.thermalState.rawValue <= ProcessInfo.ThermalState.fair.rawValue
    let boost = Self.idleSeconds() >= Self.autoIdleDelay && !Self.onBattery() && cool
    autoBoosting = boost
    return boost ? boostProfile : "eco"
  }

  /// Envoie au mineur le profil voulu s'il a changé (appelé toutes les 2 s pendant le minage).
  private func applyProfile() async {
    guard miner.running else { return }
    let wanted = effectiveProfile()
    guard wanted != appliedProfile else { return }
    if (try? await Core.call("miner_profile", ["profile": wanted])) != nil { appliedProfile = wanted }
  }

  static func onBattery() -> Bool {
    guard let info = IOPSCopyPowerSourcesInfo()?.takeRetainedValue() else { return false }
    let type = IOPSGetProvidingPowerSourceType(info)?.takeUnretainedValue() as String?
    return type == kIOPMBatteryPowerKey
  }

  // MARK: Verrouillage automatique

  func touch() { lastActivity = Date() }

  private func checkAutoLock() {
    guard walletOpen, autoLockMinutes > 0 else { return }
    if Date().timeIntervalSince(lastActivity) > Double(autoLockMinutes * 60) {
      Task { await lock() }
    }
  }

  private func installLockTriggers() {
    guard observers.isEmpty else { return }
    // Fermeture de l'app : P2Pool et le mineur s'arrêtent avec elle.
    observers.append(
      NotificationCenter.default.addObserver(forName: NSApplication.willTerminateNotification, object: nil, queue: .main) { _ in
        Core.callBlocking("miner_stop")
        Core.callBlocking("p2pool_stop")
        // Le socket des agents disparaît avec l'app.
        Core.callBlocking("agent_stop")
      })
    let lockNow: @Sendable (Notification) -> Void = { [weak self] _ in
      Task { @MainActor in await self?.lock() }
    }
    // Mise en veille de l'écran ou verrouillage de la session : on efface les clés de la mémoire.
    observers.append(
      NSWorkspace.shared.notificationCenter.addObserver(
        forName: NSWorkspace.screensDidSleepNotification, object: nil, queue: .main, using: lockNow))
    observers.append(
      NSWorkspace.shared.notificationCenter.addObserver(
        forName: NSWorkspace.willSleepNotification, object: nil, queue: .main, using: lockNow))
    observers.append(
      DistributedNotificationCenter.default().addObserver(
        forName: Notification.Name("com.apple.screenIsLocked"), object: nil, queue: .main, using: lockNow))
    // Permutation rapide d'utilisateur : la session passe en arrière-plan sans que l'écran se
    // verrouille forcément.
    observers.append(
      NSWorkspace.shared.notificationCenter.addObserver(
        forName: NSWorkspace.sessionDidResignActiveNotification, object: nil, queue: .main, using: lockNow))
    if let monitor = NSEvent.addLocalMonitorForEvents(
      matching: [.keyDown, .leftMouseDown, .scrollWheel, .mouseMoved],
      handler: { [weak self] event in
        Task { @MainActor in self?.touch() }
        return event
      })
    {
      observers.append(monitor)
    }
  }
}

/// Attend la fin de `operation`, ou `seconds` secondes au plus ; au-delà, l'opération continue
/// en arrière-plan sans bloquer l'appelant.
@MainActor
func waitAtMost(seconds: Double, _ operation: @escaping @MainActor () async -> Void) async {
  final class Once { var done = false }
  let once = Once()
  await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
    let finish: @MainActor () -> Void = {
      guard !once.done else { return }
      once.done = true
      continuation.resume()
    }
    Task { @MainActor in
      await operation()
      finish()
    }
    Task { @MainActor in
      try? await Task.sleep(for: .seconds(seconds))
      finish()
    }
  }
}
