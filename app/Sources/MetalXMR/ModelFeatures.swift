import AppKit
import Foundation
import ServiceManagement
import UniformTypeIdentifiers
import UserNotifications

/// Notifications système (paiement reçu, part trouvée). Rien n'est envoyé hors du Mac.
enum Notifier {
  /// Sans bundle (binaire lancé à la main), le centre de notifications n'existe pas.
  private static var available: Bool { Bundle.main.bundleIdentifier != nil }

  static func requestPermission() {
    guard available else { return }
    UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound]) { _, _ in }
  }

  static func post(_ title: String, _ body: String) {
    guard available else { return }
    let content = UNMutableNotificationContent()
    content.title = title
    content.body = body
    UNUserNotificationCenter.current().add(UNNotificationRequest(identifier: UUID().uuidString, content: content, trigger: nil))
  }
}

/// Ouverture de l'app à l'ouverture de session.
enum LoginItem {
  static var enabled: Bool { Bundle.main.bundleIdentifier != nil && SMAppService.mainApp.status == .enabled }

  static func set(_ on: Bool) throws {
    if on { try SMAppService.mainApp.register() } else { try SMAppService.mainApp.unregister() }
  }
}

/// Lien de paiement `monero:<adresse>?tx_amount=…&tx_description=…`.
struct MoneroURI {
  var address: String
  var amount: String?
  var note: String?

  /// Lit un lien `monero:` ; nil si le texte n'en est pas un (une adresse seule, par exemple).
  static func parse(_ text: String) -> MoneroURI? {
    let text = text.trimmingCharacters(in: .whitespacesAndNewlines)
    guard text.lowercased().hasPrefix("monero:") else { return nil }
    var rest = String(text.dropFirst("monero:".count))
    if rest.hasPrefix("//") { rest.removeFirst(2) }
    let parts = rest.split(separator: "?", maxSplits: 1).map(String.init)
    guard let address = parts.first, !address.isEmpty else { return nil }
    var uri = MoneroURI(address: address)
    for pair in (parts.count > 1 ? parts[1] : "").split(separator: "&") {
      let kv = pair.split(separator: "=", maxSplits: 1).map(String.init)
      guard kv.count == 2, let value = kv[1].removingPercentEncoding else { continue }
      switch kv[0] {
      case "tx_amount": uri.amount = value
      case "tx_description": uri.note = value
      default: break
      }
    }
    return uri
  }

  var text: String {
    var items: [String] = []
    let allowed = CharacterSet.alphanumerics.union(CharacterSet(charactersIn: "-._~"))
    if let amount, !amount.isEmpty { items.append("tx_amount=\(amount)") }
    if let note, !note.isEmpty, let encoded = note.addingPercentEncoding(withAllowedCharacters: allowed) {
      items.append("tx_description=\(encoded)")
    }
    return "monero:\(address)" + (items.isEmpty ? "" : "?" + items.joined(separator: "&"))
  }
}

/// Fichiers échangés avec un autre appareil (lecture seule, signature hors ligne).
enum Files {
  @MainActor
  static func save(_ text: String, name: String) -> Bool {
    let panel = NSSavePanel()
    panel.nameFieldStringValue = name
    guard panel.runModal() == .OK, let url = panel.url else { return false }
    do {
      try text.write(to: url, atomically: true, encoding: .utf8)
      // Lisible par l'utilisateur seul : certains de ces fichiers contiennent la clé de vue.
      try? FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: url.path)
      return true
    } catch { return false }
  }

  /// Texte d'un fichier choisi par l'utilisateur (1 Mo au plus), ou nil s'il annule.
  @MainActor
  static func open() -> String? {
    let panel = NSOpenPanel()
    panel.allowsMultipleSelection = false
    panel.canChooseDirectories = false
    guard panel.runModal() == .OK, let url = panel.url,
      let size = try? url.resourceValues(forKeys: [.fileSizeKey]).fileSize, size <= 1 << 20
    else { return nil }
    return try? String(contentsOf: url, encoding: .utf8)
  }
}

extension AppModel {
  // MARK: Hors ligne

  /// Démarre sans Tor ni nœud : pour créer un wallet et signer sur une machine isolée.
  func startOffline() async {
    do {
      _ = try await Core.call("init", ["data_dir": dataDir.path, "lang": L10n.code])
      offline = true
      torReady = false
      nodeURL = ""
      await showWalletGate()
    } catch {
      phase = .failed(error.localizedDescription)
    }
  }

  // MARK: Wallets

  /// Passe à un autre wallet de ce réseau (nom vide : celui par défaut). S'il n'existe pas
  /// encore, l'écran de création s'ouvre pour lui.
  func switchWallet(_ name: String) async {
    guard name != walletName, !switching else { return }
    switching = true
    defer { switching = false }
    phase = .starting(t("Changement de portefeuille…", "Switching wallet…"))
    if miner.running || p2pool.running { await stopMiner() }
    await stopAgent()
    await lock(keepWatching: false)
    walletName = name
    UserDefaults.standard.set(name, forKey: "walletName-\(net)")
    await showWalletGate()
  }

  /// Nom de fichier d'un wallet : lettres minuscules, chiffres et tirets (32 au plus).
  static func walletSlug(_ text: String) -> String {
    let folded = text.folding(options: [.diacriticInsensitive, .caseInsensitive], locale: nil).lowercased()
    let mapped = folded.map { ($0.isASCII && ($0.isLetter || $0.isNumber)) ? $0 : "-" }
    let slug = String(mapped).split(separator: "-").joined(separator: "-")
    return String(slug.prefix(32))
  }

  /// Crée le wallet courant de ce réseau avec les clés d'un wallet mainnet : même phrase secrète,
  /// même mot de passe. `source` : nom du wallet mainnet (vide : celui par défaut).
  func useMainnetKeys(source: String, password: String) async throws {
    let res = try await Core.call(
      "wallet_from_net", ["net": net, "wallet": walletName, "from_net": "mainnet", "from_wallet": source, "password": password])
    wallet = WalletInfo(res)
    enrollTouchID(password)
    enter()
  }

  /// Wallets mainnet dont les clés peuvent servir sur un autre réseau.
  func mainnetWallets() async -> [String] {
    (try? await Core.call("wallet_list", ["net": "mainnet"])["wallets"] as? [String]) ?? []
  }

  func walletTitle(_ name: String) -> String {
    name.isEmpty ? t("Principal", "Main") : name
  }

  // MARK: Synchronisation verrouillée

  func startWatchLoop() {
    watchTask?.cancel()
    watchTask = Task { [weak self] in
      var batch = 200
      while !Task.isCancelled {
        guard let self, self.watching else { return }
        var done = true
        let started = Date()
        if let res = try? await Core.call("watch_sync", ["max_blocks": batch, "pow": self.powCheck]) {
          if Task.isCancelled { return }
          guard res["watching"] as? Bool == true else {
            self.watching = false
            return
          }
          done = res["done"] as? Bool ?? true
          self.nodeHeight = res["tip"] as? Int ?? self.nodeHeight
          self.watchReceived = res["total_received"] as? String ?? "0"
          if let received = res["received"] as? String, received != "0", done {
            self.notify(t("Paiement reçu", "Payment received"), "+\(amt(received)) XMR")
          }
          // Vise quelques secondes par appel, comme la synchro normale.
          let seconds = Date().timeIntervalSince(started)
          if !done, seconds > 0.05 { batch = min(5000, max(50, Int(Double(batch) * 5 / seconds))) }
        }
        if done { try? await Task.sleep(for: .seconds(30)) }
      }
    }
  }

  // MARK: Notifications

  func notify(_ title: String, _ body: String) {
    guard notifications else { return }
    Notifier.post(title, body)
  }

  // MARK: Cours

  func refreshPrice() async {
    guard fiat != "off", torReady, !offline else { return }
    guard let res = try? await Core.call("price") else { return }
    var next: [String: Double] = [:]
    for key in ["eur", "usd"] { if let value = res[key] as? Double { next[key] = value } }
    if !next.isEmpty { price = next }
  }

  /// Valeur approximative d'un montant en XMR dans la devise choisie (nil : cours désactivé ou
  /// inconnu, ou réseau d'essai dont les XMR ne valent rien).
  func fiatText(_ xmr: String) -> String? {
    guard fiat != "off", net == "mainnet", let rate = price[fiat], let amount = Double(xmr) else { return nil }
    let value = (amount * rate).formatted(.currency(code: fiat.uppercased()).locale(L10n.locale))
    return "≈ \(value)"
  }

  // MARK: Minage

  static func batteryLevel() -> Int? {
    guard let info = IOPSCopyPowerSourcesInfo()?.takeRetainedValue(),
      let list = IOPSCopyPowerSourcesList(info)?.takeRetainedValue() as? [CFTypeRef]
    else { return nil }
    for source in list {
      if let d = IOPSGetPowerSourceDescription(info, source)?.takeUnretainedValue() as? [String: Any],
        let now = d[kIOPSCurrentCapacityKey] as? Int, let max = d[kIOPSMaxCapacityKey] as? Int, max > 0
      {
        return now * 100 / max
      }
    }
    return nil
  }

  /// Vrai si `hour` tombe dans la plage [début, fin), qui peut passer minuit.
  static func inSchedule(hour: Int, start: Int, end: Int) -> Bool {
    if start == end { return true }
    return start < end ? (hour >= start && hour < end) : (hour >= start || hour < end)
  }

  /// Raison de suspendre le minage maintenant, ou nil.
  func pauseReasonNow() -> String? {
    let thermal = ProcessInfo.processInfo.thermalState.rawValue
    let limit = (strictThermal ? ProcessInfo.ThermalState.fair : .serious).rawValue
    if thermal >= limit { return t("En pause : le Mac chauffe", "Paused: the Mac is warm") }
    if pauseOnBattery, Self.onBattery() { return t("En pause : sur batterie", "Paused: on battery") }
    if scheduleOn, !Self.inSchedule(hour: Calendar.current.component(.hour, from: Date()), start: scheduleStart, end: scheduleEnd) {
      return t("En pause : reprend à \(scheduleStart) h", "Paused: resumes at \(scheduleStart):00")
    }
    if idleOnly, Self.idleSeconds() < 60 { return t("En pause : vous utilisez le Mac", "Paused: you are using the Mac") }
    return nil
  }

  /// Appelé toutes les 2 s pendant le minage : graphique, réseau, parts trouvées.
  func recordMiningTick() {
    if minerTicks % 5 == 0 {
      hashHistory.append(miner.status == "mining" ? miner.hashrate10 : 0)
      if hashHistory.count > 360 { hashHistory.removeFirst(hashHistory.count - 360) }
    }
    if networkDifficulty == 0 || minerTicks % 150 == 0 { Task { await refreshNetwork() } }
    if p2pool.sharesFound > lastShares, lastShares >= 0 {
      if p2pool.sharesFound > lastShares, p2pool.status == "ready" {
        notify(t("Part P2Pool trouvée", "P2Pool share found"), t("\(p2pool.sharesFound) depuis le démarrage", "\(p2pool.sharesFound) since start"))
      }
      lastShares = p2pool.sharesFound
    }
    if miner.solo, miner.accepted > lastBlocks {
      notify(t("Bloc trouvé", "Block found"), t("La récompense arrive dans le portefeuille ; elle est dépensable après 60 blocs.", "The reward is on its way to the wallet; it can be spent after 60 blocks."))
      lastBlocks = miner.accepted
    }
  }

  func refreshNetwork() async {
    guard !offline, let res = try? await Core.call("network_info") else { return }
    networkDifficulty = Double(res["difficulty"] as? Int ?? 0)
    blockReward = Double(res["reward"] as? String ?? "") ?? 0
  }

  /// Gain moyen attendu par jour (XMR) à ce hashrate. Une espérance : avec P2Pool les paiements
  /// arrivent par à-coups, et rien n'est garanti sur une journée donnée.
  func expectedPerDay(hashrate: Double) -> Double? {
    guard networkDifficulty > 0, blockReward > 0, hashrate > 0 else { return nil }
    return hashrate * 86_400 / networkDifficulty * blockReward
  }

  /// Récompenses de minage reçues par ce wallet : total, et sur les 7 derniers jours.
  var miningEarnings: (total: Double, week: Double, count: Int) {
    let rewards = history.filter { $0.coinbase }
    let weekAgo = Date().addingTimeInterval(-7 * 86_400)
    let total = rewards.reduce(0.0) { $0 + (Double($1.amount) ?? 0) }
    let week = rewards.filter { ($0.time ?? .distantPast) > weekAgo }.reduce(0.0) { $0 + (Double($1.amount) ?? 0) }
    return (total, week, rewards.count)
  }

  func runBench() async {
    guard !benchBusy else { return }
    benchBusy = true
    defer { benchBusy = false }
    do {
      let res = try await Core.call("bench", ["secs": 4])
      bench = ["eco": res["eco"] as? Double ?? 0, "balanced": res["balanced"] as? Double ?? 0, "max": res["max"] as? Double ?? 0]
      benchError = nil
    } catch { benchError = error.localizedDescription }
  }

  /// Adresse publique vers laquelle miner au lancement, wallet verrouillé (par réseau).
  var miningAddress: String { UserDefaults.standard.string(forKey: "miningAddress-\(net)") ?? "" }

  /// Garde (ou oublie) l'adresse de minage selon l'option « miner au lancement ».
  func rememberMiningAddress() {
    let key = "miningAddress-\(net)"
    if !mineAtLaunch {
      for n in ["mainnet", "stagenet", "testnet"] { UserDefaults.standard.removeObject(forKey: "miningAddress-\(n)") }
    } else if !wallet.address.isEmpty, walletName.isEmpty {
      UserDefaults.standard.set(wallet.address, forKey: key)
    }
  }

  func autoStartMining() async {
    guard mineAtLaunch, !miner.running, !offline else { return }
    // P2Pool a besoin de l'adresse ; un pool distant aussi (c'est l'identifiant du mineur).
    guard !miningAddress.isEmpty else { return }
    await startMiner()
  }

  func setLaunchAtLogin(_ on: Bool) {
    do {
      try LoginItem.set(on)
      loginItemError = nil
    } catch { loginItemError = error.localizedDescription }
    launchAtLogin = LoginItem.enabled
  }

  // MARK: Nœuds

  func addFavoriteNode(_ url: String) {
    let url = url.trimmingCharacters(in: .whitespacesAndNewlines)
    guard !url.isEmpty, !favoriteNodes.contains(url) else { return }
    favoriteNodes.append(url)
  }

  func removeFavoriteNode(_ url: String) {
    favoriteNodes.removeAll { $0 == url }
    if customNode == url { customNode = "" }
  }

  /// Mesure le temps de réponse d'un nœud à travers Tor.
  func pingNode(_ url: String) async {
    nodeLatency[url] = "…"
    do {
      let res = try await Core.call("node_ping", ["url": url])
      let ms = res["ms"] as? Int ?? 0
      nodeLatency[url] = ms >= 1000 ? String(format: "%.1f s", locale: L10n.locale, Double(ms) / 1000) : "\(ms) ms"
    } catch {
      nodeLatency[url] = t("injoignable", "unreachable")
    }
  }

  // MARK: Libellés, notes, carnet

  func setLabel(index: Int, label: String) async {
    _ = try? await Core.call("set_label", ["index": index, "label": label])
    await refreshLists()
  }

  func setNote(tx: String, note: String) async {
    _ = try? await Core.call("set_note", ["tx": tx, "note": note])
    await refreshLists()
  }

  func saveContact(name: String, address: String) async throws {
    contacts = Contact.list(try await Core.callAny("contact_save", ["name": name, "address": address]))
  }

  func deleteContact(_ address: String) async {
    if let list = try? await Core.callAny("contact_delete", ["address": address]) { contacts = Contact.list(list) }
  }

  func contactName(_ address: String?) -> String? {
    guard let address else { return nil }
    return contacts.first { $0.address == address }?.name
  }

  // MARK: Preuves, export

  /// Preuve de paiement prête à transmettre : identifiant, clé de transaction, destinataires.
  func txProof(_ tx: String) async throws -> String {
    let r = try await Core.call("tx_proof", ["tx": tx])
    let dests = Dest.list(r["dests"]).map { "\($0.dest) (\($0.amount) XMR)" }.joined(separator: "\n")
    return t(
      "Preuve de paiement Monero\nTransaction : \(tx)\nClé de transaction : \(r["tx_key"] as? String ?? "")\nDestinataire :\n\(dests)\nÀ vérifier avec « check_tx_key » du portefeuille Monero officiel.",
      "Monero payment proof\nTransaction: \(tx)\nTransaction key: \(r["tx_key"] as? String ?? "")\nRecipient:\n\(dests)\nVerify it with “check_tx_key” in the official Monero wallet.")
  }

  /// Historique au format CSV (séparateur virgule, UTF-8), pour un tableur ou la comptabilité.
  func historyCSV() -> String {
    func cell(_ text: String) -> String {
      // Guillemets doublés ; une cellule qui commence par = + - @ est neutralisée pour qu'un
      // tableur ne l'exécute pas comme une formule (une note peut contenir n'importe quoi).
      var text = text
      if let first = text.first, "=+-@".contains(first) { text = "'" + text }
      return "\"" + text.replacingOccurrences(of: "\"", with: "\"\"") + "\""
    }
    let iso = ISO8601DateFormatter()
    var lines = ["date,type,amount_xmr,fee_xmr,txid,block,recipient,label,note"]
    for tx in history {
      let kind = tx.coinbase ? "mining" : (tx.incoming ? "received" : "sent")
      let amount = (tx.incoming ? "" : "-") + tx.amount
      let recipient = tx.dests.isEmpty ? (tx.dest ?? "") : tx.dests.map { "\($0.dest):\($0.amount)" }.joined(separator: " ")
      let fields = [
        tx.time.map { iso.string(from: $0) } ?? "", kind, amount, tx.fee ?? "", tx.id, tx.height.map(String.init) ?? "",
        recipient, tx.label ?? contactName(tx.dest) ?? "", tx.note ?? "",
      ]
      lines.append(fields.map(cell).joined(separator: ","))
    }
    return lines.joined(separator: "\n") + "\n"
  }

  // MARK: Lecture seule et signature hors ligne

  func exportViewOnly(password: String) async throws -> String {
    try await Core.call("view_only_export", ["password": password])["file"] as? String ?? ""
  }

  func restoreViewOnly(file: String?, address: String, viewKey: String, height: Int, password: String) async throws {
    var params: [String: Any] = ["net": net, "wallet": walletName, "password": password]
    if let file { params["file"] = file } else {
      params["address"] = address
      params["view_key"] = viewKey
      params["restore_height"] = height
    }
    wallet = WalletInfo(try await Core.call("wallet_restore_view", params))
    enter()
  }

  /// Fichier de la transaction préparée, à signer sur la machine hors ligne.
  func unsignedExport() async throws -> String {
    try await Core.call("unsigned_export")["file"] as? String ?? ""
  }

  /// Machine hors ligne : relit le fichier et dit ce qui sera signé.
  func offlineReview(file: String) async throws -> Prepared {
    Prepared(try await Core.call("offline_review", ["file": file]))
  }

  func offlineSign(password: String) async throws -> String {
    try await Core.call("offline_sign", ["password": password])["file"] as? String ?? ""
  }

  func offlineCancel() async { _ = try? await Core.call("offline_cancel") }

  /// Diffuse une transaction signée hors ligne. Renvoie son identifiant.
  func publishSigned(file: String) async throws -> String {
    let r = try await Core.call("publish_signed", ["file": file])
    if let w = r["wallet"] as? [String: Any] { wallet = WalletInfo(w) }
    await refreshLists()
    return r["tx"] as? String ?? ""
  }

  func exportOutputs() async throws -> String {
    try await Core.call("export_outputs")["file"] as? String ?? ""
  }

  func keyImagesFor(file: String, password: String) async throws -> String {
    try await Core.call("key_images_for", ["file": file, "password": password])["file"] as? String ?? ""
  }

  /// Importe les images de clé, puis rescanne pour reconnaître les dépenses. Renvoie leur nombre.
  func importKeyImages(file: String) async throws -> Int {
    let r = try await Core.call("import_key_images", ["file": file])
    if let w = r["wallet"] as? [String: Any] { wallet = WalletInfo(w) }
    history = []
    syncStart = wallet.scannedHeight
    if !offline { startSyncLoop() }
    await refreshLists()
    return r["count"] as? Int ?? 0
  }
}
