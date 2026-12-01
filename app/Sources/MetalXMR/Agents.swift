import SwiftUI

// MARK: Agents IA (voir native/src/agent.rs pour le modèle de sécurité)

/// Demande de paiement d'un agent, et ce qu'elle est devenue.
struct AgentRequest: Identifiable {
  let id: String
  let time: Date
  let agent: String
  let dest: String
  let amount: String
  let fee: String
  /// Texte écrit par l'agent : à lire comme une affirmation, pas comme un fait.
  let reason: String
  /// pending, sent, denied, expired, failed, swept.
  let status: String
  let tx: String
  /// Motif de la demande d'approbation : new_recipient, over_payment_limit, over_daily_limit.
  let why: String
  let by: String
  let error: String
  let expires: Date?

  init(_ d: [String: Any]) {
    id = d["id"] as? String ?? UUID().uuidString
    time = Date(timeIntervalSince1970: d["time"] as? Double ?? 0)
    agent = d["agent"] as? String ?? ""
    dest = d["dest"] as? String ?? ""
    amount = d["amount"] as? String ?? "0"
    fee = d["fee"] as? String ?? "0"
    reason = d["reason"] as? String ?? ""
    status = d["status"] as? String ?? ""
    tx = d["tx"] as? String ?? ""
    why = d["why"] as? String ?? ""
    by = d["by"] as? String ?? ""
    error = d["error"] as? String ?? ""
    expires = (d["expires"] as? Double).map { Date(timeIntervalSince1970: $0) }
  }
}

struct AgentToken: Identifiable {
  let name: String
  let created: Date
  var id: String { name }
}

struct AgentInfo {
  /// Le portefeuille d'agent existe pour ce wallet.
  var configured = false
  /// Une session est ouverte : `mxmr` peut joindre l'app.
  var active = false
  var until = Date.distantPast
  var paused = false
  var keepWhenLocked = false
  var address = ""
  var balance = "0"
  var unlocked = "0"
  var spentToday = "0"
  var maxPerPayment = "0.05"
  var maxPerDay = "0.2"
  var approveNewRecipients = true
  var tokens: [AgentToken] = []
  var trusted: [String] = []
  var pending: [AgentRequest] = []
  var log: [AgentRequest] = []

  init() {}
  init(_ d: [String: Any]) {
    configured = d["configured"] as? Bool ?? false
    active = d["active"] as? Bool ?? false
    until = Date(timeIntervalSince1970: d["until"] as? Double ?? 0)
    paused = d["paused"] as? Bool ?? false
    keepWhenLocked = d["keep_when_locked"] as? Bool ?? false
    address = d["address"] as? String ?? ""
    balance = d["balance"] as? String ?? "0"
    unlocked = d["unlocked"] as? String ?? "0"
    spentToday = d["spent_today"] as? String ?? "0"
    if let policy = d["policy"] as? [String: Any] {
      maxPerPayment = policy["max_per_payment"] as? String ?? maxPerPayment
      maxPerDay = policy["max_per_day"] as? String ?? maxPerDay
      approveNewRecipients = policy["approve_new_recipients"] as? Bool ?? true
    }
    tokens = (d["tokens"] as? [[String: Any]] ?? []).map {
      AgentToken(name: $0["name"] as? String ?? "", created: Date(timeIntervalSince1970: $0["created"] as? Double ?? 0))
    }
    trusted = d["trusted"] as? [String] ?? []
    pending = (d["pending"] as? [[String: Any]] ?? []).map(AgentRequest.init)
    log = (d["log"] as? [[String: Any]] ?? []).map(AgentRequest.init)
  }
}

extension AppModel {
  /// Relit l'état des agents et signale les nouvelles demandes à approuver.
  func refreshAgent() async {
    #if DEMO
      return
    #else
      guard phase == .ready || agent.active, let info = try? await Core.call("agent_info") else { return }
      // Verrouillé sans session : le moteur ne peut plus lire la configuration, on garde ce qu'on sait.
      if phase != .ready, info["active"] as? Bool != true {
        agent.active = false
        agent.pending = []
        return
      }
      applyAgent(info)
    #endif
  }

  func applyAgent(_ info: [String: Any]) {
    agent = AgentInfo(info)
    for request in agent.pending where !notifiedRequests.contains(request.id) {
      notifiedRequests.insert(request.id)
      // Hors du réglage « notifications » : sans ce signal, l'agent attend pour rien.
      Notifier.post(
        t("Un agent demande un paiement", "An agent is asking for a payment"),
        t("\(amt(request.amount)) XMR · ouvrez MetalXMR pour approuver ou refuser", "\(amt(request.amount)) XMR · open MetalXMR to approve or deny"))
    }
  }

  func setupAgent(password: String) async throws {
    applyAgent(try await Core.call("agent_setup", ["password": password]))
  }

  func startAgent(password: String, hours: Int, keepWhenLocked: Bool) async throws {
    Notifier.requestPermission()
    applyAgent(try await Core.call("agent_start", ["password": password, "hours": hours, "keep_when_locked": keepWhenLocked]))
  }

  func stopAgent() async {
    _ = try? await Core.call("agent_stop")
    agent.active = false
    agent.pending = []
  }

  func pauseAgent(_ paused: Bool) async {
    _ = try? await Core.call("agent_pause", ["paused": paused])
    await refreshAgent()
  }

  func setAgentPolicy(password: String, perPayment: String, perDay: String, approveNew: Bool) async throws {
    applyAgent(try await Core.call("agent_policy", [
      "password": password, "max_per_payment": perPayment, "max_per_day": perDay, "approve_new_recipients": approveNew,
    ]))
  }

  /// Crée le jeton d'un agent et le rend : il n'est montré que cette fois.
  func createAgentToken(password: String, name: String) async throws -> String {
    let info = try await Core.call("agent_token_create", ["password": password, "name": name])
    applyAgent(info)
    return info["token"] as? String ?? ""
  }

  func revokeAgentToken(_ name: String) async {
    if let info = try? await Core.call("agent_token_revoke", ["name": name]) { applyAgent(info) }
  }

  func trustRecipient(password: String, address: String) async throws {
    applyAgent(try await Core.call("agent_trust", ["password": password, "address": address]))
  }

  func untrustRecipient(_ address: String) async {
    if let info = try? await Core.call("agent_untrust", ["address": address]) { applyAgent(info) }
  }

  func approveAgentRequest(_ id: String, password: String, trust: Bool) async throws {
    applyAgent(try await Core.call("agent_approve", ["id": id, "password": password, "trust": trust]))
  }

  func denyAgentRequest(_ id: String) async {
    if let info = try? await Core.call("agent_deny", ["id": id]) { applyAgent(info) }
  }

  /// Reprend le solde disponible du portefeuille d'agent vers l'adresse principale.
  func sweepAgent(password: String) async throws {
    applyAgent(try await Core.call("agent_sweep", ["password": password]))
  }

  /// Prépare l'alimentation du portefeuille d'agent, découpée en plusieurs sorties : après un
  /// paiement, la monnaie est bloquée une vingtaine de minutes, et l'agent paie avec les autres.
  func prepareAgentFunding(amount: String) async throws -> Prepared {
    let normalized = amount.trimmingCharacters(in: .whitespaces).replacingOccurrences(of: ",", with: ".")
    guard let total = Decimal(string: normalized, locale: Locale(identifier: "en_US_POSIX")), total > 0 else {
      throw CoreError(message: t("Montant invalide", "Invalid amount"))
    }
    // Quatre sorties égales, tant que chacune reste au-dessus de la poussière.
    let parts = total >= Decimal(string: "0.004")! ? 4 : 1
    var share = total / Decimal(parts)
    var rounded = Decimal()
    NSDecimalRound(&rounded, &share, 12, .down)
    let text = NSDecimalNumber(decimal: rounded).stringValue
    return try await prepareSend(dests: Array(repeating: Dest(dest: agent.address, amount: text), count: parts), priority: "normal")
  }
}

struct AgentsView: View {
  @EnvironmentObject var model: AppModel
  /// Mot de passe retapé, quand Touch ID n'est pas disponible pour ce wallet.
  @State private var password = ""
  @State private var error: String?
  @State private var busy = false
  @State private var hours = 8
  @State private var keepWhenLocked = false
  @State private var perPayment = ""
  @State private var perDay = ""
  @State private var approveNew = true
  @State private var newAgent = ""
  /// Jeton tout juste créé : affiché une fois, jusqu'à ce que l'utilisateur le ferme.
  @State private var freshToken: String?
  @State private var copied: String?
  @State private var newTrusted = ""
  @State private var fundAmount = ""
  @State private var funding: Prepared?
  @State private var notice: String?

  private var agent: AgentInfo { model.agent }

  var body: some View {
    Group {
      if model.net == "mainnet" {
        unavailable(
          t("Stagenet seulement, pour l'instant", "Stagenet only, for now"),
          t("Laisser un agent IA payer est nouveau et n'a pas été audité. La fonction s'essaie d'abord sur stagenet, où les XMR n'ont aucune valeur.", "Letting an AI agent pay is new and unaudited. It is tried on stagenet first, where XMR have no value."))
      } else if model.wallet.viewOnly {
        unavailable(
          t("Indisponible en lecture seule", "Unavailable for a view-only wallet"),
          t("Le portefeuille d'agent est dérivé de la phrase secrète, que ce portefeuille n'a pas.", "The agent wallet is derived from the secret phrase, which this wallet does not have."))
      } else if !agent.configured {
        intro
      } else {
        HStack(alignment: .top, spacing: 18) {
          VStack(spacing: 18) {
            sessionCard
            if !agent.pending.isEmpty { pendingCard }
            ErrorText(text: error)
            if let notice { Text(notice).font(.system(size: 13)).foregroundStyle(Theme.good) }
            fundCard
            logCard
          }
          VStack(spacing: 18) {
            if !model.touchIDReady { passwordCard }
            limitsCard
            tokensCard
            trustedCard
            commandCard
          }
          .frame(width: 340)
        }
      }
    }
    .task {
      await model.refreshAgent()
      perPayment = agent.maxPerPayment
      perDay = agent.maxPerDay
      approveNew = agent.approveNewRecipients
    }
  }

  // MARK: Confirmation

  /// Le mot de passe du wallet pour une action sensible : par Touch ID s'il est prêt, sinon celui
  /// retapé dans la carte « Confirmation ». nil : annulé ou manquant.
  private func authorize(_ reason: String) async -> String? {
    if model.touchIDReady {
      do {
        return try await model.passwordFromTouchID(reason: reason)
      } catch {
        self.error = error.localizedDescription
        return nil
      }
    }
    guard !password.isEmpty else {
      error = t("Tapez le mot de passe du portefeuille dans « Confirmation ».", "Type the wallet password under “Confirmation”.")
      return nil
    }
    return password
  }

  private func run(_ reason: String, _ action: @escaping (String) async throws -> Void) {
    guard !busy else { return }
    busy = true
    Task {
      defer { busy = false }
      guard let secret = await authorize(reason) else { return }
      do {
        try await action(secret)
        error = nil
      } catch {
        self.error = error.localizedDescription
        notice = nil
      }
    }
  }

  // MARK: Cartes

  private func unavailable(_ title: String, _ text: String) -> some View {
    Card {
      VStack(alignment: .leading, spacing: 8) {
        Text(title).font(.system(size: 17, weight: .medium))
        Text(text).caption()
      }
    }
  }

  private var intro: some View {
    VStack(spacing: 18) {
      GlowCard {
        VStack(alignment: .leading, spacing: 14) {
          Text(t("Laissez un agent IA payer en Monero", "Let an AI agent pay in Monero")).font(.system(size: 22, weight: .medium))
          Text(t("Un agent (Claude Code ou autre) utilise la commande mxmr pour payer, dans les limites que vous fixez. Il n'a jamais vos clés.", "An agent (Claude Code or another) uses the mxmr command to pay, within the limits you set. It never holds your keys."))
            .font(.system(size: 14)).foregroundStyle(Theme.secondary)
          point("wallet.pass", t("Un portefeuille à part", "A wallet of its own"), t("L'agent ne touche jamais à votre portefeuille principal. Vous alimentez le sien : la perte maximale est ce que vous y mettez.", "The agent never touches your main wallet. You fund its own: the most you can lose is what you put in."))
          point("hand.raised", t("Vos limites, votre accord", "Your limits, your approval"), t("Un plafond par paiement et par jour. Au-delà, ou vers un destinataire inconnu, rien ne part sans votre empreinte.", "A cap per payment and per day. Beyond it, or to an unknown recipient, nothing leaves without your fingerprint."))
          point("clock", t("Une session bornée", "A bounded session"), t("L'accès s'ouvre pour quelques heures et se coupe d'un clic.", "Access opens for a few hours and is cut with one click."))
          if !model.touchIDReady { SecureField(t("Mot de passe du portefeuille", "Wallet password"), text: $password).field() }
          ErrorText(text: error)
          Button(busy ? t("Création…", "Creating…") : t("Créer le portefeuille d'agent", "Create the agent wallet")) {
            run(t("créer le portefeuille d'agent", "create the agent wallet")) { secret in
              try await model.setupAgent(password: secret)
              password = ""
            }
          }
          .buttonStyle(.pill).disabled(busy)
          Text(t("Il est dérivé de votre phrase secrète : la restaurer suffit à le retrouver. Un programme malveillant de votre session peut toujours s'en prendre à l'app : n'y laissez que ce que vous acceptez de perdre.", "It is derived from your secret phrase: restoring it is enough to get it back. Malware in your session can still go after the app: leave there only what you accept to lose."))
            .caption()
        }
      }
      .frame(maxWidth: 560)
    }
    .frame(maxWidth: .infinity, alignment: .leading)
  }

  private func point(_ icon: String, _ title: String, _ text: String) -> some View {
    HStack(alignment: .top, spacing: 12) {
      Image(systemName: icon).font(.system(size: 16)).foregroundStyle(Theme.good).frame(width: 24)
      VStack(alignment: .leading, spacing: 2) {
        Text(title).font(.system(size: 14, weight: .medium))
        Text(text).caption()
      }
    }
  }

  private var passwordCard: some View {
    Card {
      VStack(alignment: .leading, spacing: 10) {
        CardTitle(t("Confirmation", "Confirmation"), info: t("Tout ce qui élargit ce qu'un agent peut faire (ouvrir une session, relever une limite, créer un jeton, approuver un paiement) exige le mot de passe du portefeuille. Avec Touch ID activé, l'empreinte le remplace.", "Anything that widens what an agent can do (opening a session, raising a limit, creating a token, approving a payment) requires the wallet password. With Touch ID on, your fingerprint replaces it."))
        SecureField(t("Mot de passe du portefeuille", "Wallet password"), text: $password).field()
      }
    }
  }

  private var sessionCard: some View {
    GlowCard {
      VStack(alignment: .leading, spacing: 14) {
        HStack(alignment: .center, spacing: 24) {
          VStack(alignment: .leading, spacing: 6) {
            Text(sessionLine).font(.system(size: 14)).foregroundStyle(agent.paused ? Theme.warn : Theme.secondary)
            AmountText(amount: amt(agent.active ? agent.balance : "—"), unit: agent.active ? "XMR" : "", size: 44)
            if agent.active {
              Text(t("\(amt(agent.unlocked)) disponibles · \(amt(agent.spentToday)) dépensés en 24 h", "\(amt(agent.unlocked)) available · \(amt(agent.spentToday)) spent in 24 h"))
                .font(.system(size: 13)).foregroundStyle(Theme.secondary)
            }
          }
          Spacer()
          if agent.active {
            Button(agent.paused ? t("Reprendre", "Resume") : t("Suspendre", "Pause")) { Task { await model.pauseAgent(!agent.paused) } }
              .buttonStyle(.pillSmall)
            Button(t("Couper l'accès", "Turn off")) { Task { await model.stopAgent() } }.buttonStyle(.pillSmall)
          } else {
            Button(t("Ouvrir une session", "Open a session")) {
              run(t("ouvrir une session d'agent de \(hours) h", "open a \(hours) h agent session")) { secret in
                try await model.startAgent(password: secret, hours: hours, keepWhenLocked: keepWhenLocked)
              }
            }
            .buttonStyle(.pillSmallPrimary).disabled(busy)
          }
        }
        if !agent.active {
          HStack(spacing: 14) {
            Segments(selection: $hours, options: [(1, "1 h"), (8, "8 h"), (24, "24 h")]).frame(width: 200)
            Toggle(isOn: $keepWhenLocked) {
              Text(t("Garder la session quand le portefeuille se verrouille", "Keep the session when the wallet locks")).font(.system(size: 13))
            }
            .toggleStyle(.switch).tint(Theme.good)
          }
          Text(t("Sans session, la commande mxmr ne peut rien : ni lire le solde, ni payer.", "Without a session the mxmr command can do nothing: neither read the balance nor pay."))
            .caption()
        }
      }
      .padding(6)
    }
  }

  private var sessionLine: String {
    guard agent.active else { return t("Accès des agents coupé", "Agent access is off") }
    if agent.paused { return t("Agents suspendus : toute demande est refusée", "Agents paused: every request is refused") }
    let end = agent.until.formatted(date: .omitted, time: .shortened)
    return agent.keepWhenLocked
      ? t("Session ouverte jusqu'à \(end), même verrouillé", "Session open until \(end), even when locked")
      : t("Session ouverte jusqu'à \(end)", "Session open until \(end)")
  }

  private func whyText(_ why: String) -> String {
    switch why {
    case "new_recipient": t("Destinataire jamais approuvé", "Recipient never approved")
    case "over_payment_limit": t("Au-dessus du plafond par paiement", "Above the per-payment limit")
    case "over_daily_limit": t("Au-dessus du plafond du jour", "Above the daily limit")
    default: why
    }
  }

  private var pendingCard: some View {
    Card {
      VStack(alignment: .leading, spacing: 14) {
        CardTitle(t("À approuver", "Waiting for you"), info: t("Le motif est écrit par l'agent : c'est ce qu'il affirme, pas un fait vérifié. Vérifiez l'adresse et le montant vous-même. Une demande sans réponse expire au bout de 15 minutes.", "The reason is written by the agent: it is what it claims, not a verified fact. Check the address and the amount yourself. A request left unanswered expires after 15 minutes."))
        ForEach(agent.pending) { request in
          VStack(alignment: .leading, spacing: 8) {
            HStack(alignment: .firstTextBaseline) {
              Text("\(amt(request.amount)) XMR").font(.system(size: 20, weight: .medium)).monospacedDigit()
              Spacer()
              Text(whyText(request.why)).font(.system(size: 12, weight: .medium)).foregroundStyle(Theme.warn)
            }
            Text(model.contactName(request.dest).map { "\($0) · \(request.dest)" } ?? request.dest)
              .font(.system(size: 12, design: .monospaced)).foregroundStyle(Theme.secondary).textSelection(.enabled)
            Text(t("\(request.agent) dit : « \(request.reason) »", "\(request.agent) says: “\(request.reason)”"))
              .font(.system(size: 13)).foregroundStyle(Theme.secondary)
            HStack(spacing: 10) {
              Button(t("Approuver", "Approve")) { approve(request, trust: false) }.buttonStyle(.pillSmallPrimary)
              if request.why == "new_recipient" {
                Button(t("Approuver et faire confiance", "Approve and trust")) { approve(request, trust: true) }.buttonStyle(.pillSmall)
                  .help(t("Ce destinataire pourra ensuite être payé sans vous, dans les limites.", "This recipient can then be paid without you, within the limits."))
              }
              Button(t("Refuser", "Deny")) { Task { await model.denyAgentRequest(request.id) } }.buttonStyle(.pillSmall)
            }
            .disabled(busy)
          }
          .padding(12)
          .background(Theme.control.opacity(0.6), in: RoundedRectangle(cornerRadius: 16, style: .continuous))
        }
      }
    }
  }

  private func approve(_ request: AgentRequest, trust: Bool) {
    run(t("approuver l'envoi de \(amt(request.amount)) XMR par un agent", "approve an agent sending \(amt(request.amount)) XMR")) { secret in
      try await model.approveAgentRequest(request.id, password: secret, trust: trust)
    }
  }

  private var fundCard: some View {
    Card {
      VStack(alignment: .leading, spacing: 12) {
        CardTitle(t("Alimenter", "Fund"), info: t("L'envoi part de votre portefeuille principal vers celui de l'agent, découpé en quatre sorties : après un paiement, la monnaie rendue est bloquée une vingtaine de minutes, et l'agent paie alors avec les autres. Les fonds sont utilisables après 10 confirmations.", "The transfer goes from your main wallet to the agent's, split into four outputs: after a payment the change is locked for about twenty minutes, and the agent pays with the others meanwhile. Funds are usable after 10 confirmations."))
        if let funding {
          Text(t("\(amt(funding.amount)) XMR vers le portefeuille d'agent · frais \(amt(funding.fee)) XMR", "\(amt(funding.amount)) XMR to the agent wallet · fee \(amt(funding.fee)) XMR"))
            .font(.system(size: 14)).monospacedDigit()
          HStack(spacing: 10) {
            Button(t("Confirmer l'envoi", "Confirm the transfer")) {
              run(t("alimenter le portefeuille d'agent de \(amt(funding.amount)) XMR", "fund the agent wallet with \(amt(funding.amount)) XMR")) { secret in
                _ = try await model.commitSend(password: secret)
                self.funding = nil
                fundAmount = ""
                notice = t("Alimentation envoyée : disponible après 10 confirmations.", "Funding sent: available after 10 confirmations.")
              }
            }
            .buttonStyle(.pillSmallPrimary)
            Button(t("Annuler", "Cancel")) {
              self.funding = nil
              Task { await model.cancelSend() }
            }
            .buttonStyle(.pillSmall)
          }
          .disabled(busy)
        } else {
          HStack(spacing: 10) {
            TextField(t("Montant en XMR", "Amount in XMR"), text: $fundAmount).field()
            Button(t("Préparer", "Prepare")) {
              Task {
                do {
                  funding = try await model.prepareAgentFunding(amount: fundAmount)
                  error = nil
                } catch { self.error = error.localizedDescription }
              }
            }
            .buttonStyle(.pillSmall).disabled(fundAmount.isEmpty || agent.address.isEmpty)
            Button(t("Tout reprendre", "Take it all back")) {
              run(t("reprendre les fonds du portefeuille d'agent", "take the agent wallet's funds back")) { secret in
                try await model.sweepAgent(password: secret)
                notice = t("Les fonds disponibles reviennent vers votre portefeuille principal.", "The available funds are on their way back to your main wallet.")
              }
            }
            .buttonStyle(.pillSmall).disabled(!agent.active || busy)
          }
          if !agent.active {
            Text(t("Ouvrez une session pour voir le solde de l'agent, l'alimenter ou reprendre ses fonds.", "Open a session to see the agent's balance, fund it or take its funds back.")).caption()
          }
        }
      }
    }
  }

  private func statusText(_ request: AgentRequest) -> (String, Color) {
    switch request.status {
    case "sent": (request.by == "auto" ? t("Payé seul", "Paid on its own") : t("Payé, approuvé", "Paid, approved"), Theme.good)
    case "pending": (t("En attente", "Waiting"), Theme.warn)
    case "denied": (t("Refusé", "Denied"), Theme.secondary)
    case "expired": (t("Expiré", "Expired"), Theme.secondary)
    case "swept": (t("Repris", "Taken back"), Theme.secondary)
    default: (t("Échec", "Failed"), Theme.accent)
    }
  }

  private var logCard: some View {
    Card(padding: 8) {
      VStack(alignment: .leading, spacing: 0) {
        Text(t("Journal", "Log")).font(.system(size: 15, weight: .medium))
          .padding(.horizontal, 12).padding(.top, 10).padding(.bottom, 6)
        if agent.log.isEmpty {
          Text(agent.active ? t("Aucune demande pour l'instant.", "No requests yet.") : t("Le journal s'affiche pendant une session.", "The log shows during a session."))
            .caption().padding(.horizontal, 12).padding(.vertical, 14)
        } else {
          ForEach(agent.log) { request in
            let status = statusText(request)
            HStack(alignment: .top, spacing: 12) {
              VStack(alignment: .leading, spacing: 2) {
                Text(request.reason).font(.system(size: 13)).lineLimit(2)
                Text([request.agent, request.time.formatted(date: .abbreviated, time: .shortened), request.error].filter { !$0.isEmpty }.joined(separator: " · "))
                  .font(.system(size: 12)).foregroundStyle(Theme.secondary).lineLimit(2)
              }
              Spacer(minLength: 8)
              VStack(alignment: .trailing, spacing: 2) {
                Text("\(amt(request.amount)) XMR").font(.system(size: 13, weight: .medium)).monospacedDigit()
                Text(status.0).font(.system(size: 12)).foregroundStyle(status.1)
              }
            }
            .padding(.vertical, 8).padding(.horizontal, 12)
          }
        }
      }
    }
  }

  private var limitsCard: some View {
    Card {
      VStack(alignment: .leading, spacing: 12) {
        CardTitle(t("Limites", "Limits"), info: t("Dans ces limites et vers un destinataire de confiance, l'agent paie sans vous. Tout le reste attend votre accord. Les limites sont gardées dans le coffre chiffré de votre portefeuille : l'agent ne peut pas les modifier.", "Within these limits and to a trusted recipient, the agent pays without you. Everything else waits for your approval. The limits are kept in your wallet's encrypted vault: the agent cannot change them."))
        HStack(spacing: 10) {
          VStack(alignment: .leading, spacing: 4) {
            Text(t("Par paiement (XMR)", "Per payment (XMR)")).font(.system(size: 12)).foregroundStyle(Theme.secondary)
            TextField("0.05", text: $perPayment).field()
          }
          VStack(alignment: .leading, spacing: 4) {
            Text(t("Par 24 h (XMR)", "Per 24 h (XMR)")).font(.system(size: 12)).foregroundStyle(Theme.secondary)
            TextField("0.2", text: $perDay).field()
          }
        }
        Toggle(isOn: $approveNew) {
          Text(t("Approuver chaque nouveau destinataire", "Approve every new recipient")).font(.system(size: 14))
        }
        .toggleStyle(.switch).tint(Theme.good)
        Button(t("Enregistrer", "Save")) {
          run(t("changer les limites des agents", "change the agents' limits")) { secret in
            try await model.setAgentPolicy(
              password: secret, perPayment: perPayment.replacingOccurrences(of: ",", with: "."),
              perDay: perDay.replacingOccurrences(of: ",", with: "."), approveNew: approveNew)
            notice = t("Limites enregistrées.", "Limits saved.")
          }
        }
        .buttonStyle(.pillSmall)
        .disabled(busy || (perPayment == agent.maxPerPayment && perDay == agent.maxPerDay && approveNew == agent.approveNewRecipients))
      }
    }
  }

  private var tokensCard: some View {
    Card {
      VStack(alignment: .leading, spacing: 12) {
        CardTitle(t("Agents autorisés", "Authorized agents"), info: t("Chaque agent a son jeton, montré une seule fois. Donnez-le à mxmr avec « mxmr login » (collez-le quand il le demande), jamais dans une conversation. Révoquer un jeton coupe cet agent tout de suite.", "Each agent has its own token, shown once. Give it to mxmr with “mxmr login” (paste it when asked), never in a chat. Revoking a token cuts that agent off at once."))
        ForEach(agent.tokens) { token in
          HStack(spacing: 10) {
            Image(systemName: "key").foregroundStyle(Theme.secondary)
            VStack(alignment: .leading, spacing: 1) {
              Text(token.name).font(.system(size: 14, weight: .medium))
              Text(token.created.formatted(date: .abbreviated, time: .omitted)).font(.system(size: 12)).foregroundStyle(Theme.secondary)
            }
            Spacer()
            Button(t("Révoquer", "Revoke")) { Task { await model.revokeAgentToken(token.name) } }.buttonStyle(.pillSmall)
          }
        }
        if let freshToken {
          VStack(alignment: .leading, spacing: 8) {
            Text(t("Jeton créé. Il ne sera plus affiché :", "Token created. It will not be shown again:")).font(.system(size: 13, weight: .medium))
            Text(freshToken).font(.system(size: 11, design: .monospaced)).textSelection(.enabled).lineLimit(2)
              .background(ScreenCaptureGuard())
            HStack(spacing: 10) {
              Button(copied == "token" ? t("Copié", "Copied") : t("Copier le jeton", "Copy the token")) {
                copyToClipboard(freshToken)
                copied = "token"
              }
              .buttonStyle(.pillSmallPrimary)
              Button(t("Fermer", "Done")) { self.freshToken = nil; copied = nil }.buttonStyle(.pillSmall)
            }
            // Le jeton passe du presse-papiers à l'entrée standard : il n'apparaît ni dans la
            // commande, ni dans l'historique du terminal.
            Text(t("Puis, dans le terminal : pbpaste | mxmr login", "Then, in the terminal: pbpaste | mxmr login"))
              .font(.system(size: 12, design: .monospaced)).foregroundStyle(Theme.secondary).textSelection(.enabled)
          }
          .padding(12)
          .background(Theme.control.opacity(0.6), in: RoundedRectangle(cornerRadius: 16, style: .continuous))
        } else {
          HStack(spacing: 10) {
            TextField(t("Nom (ex. Claude Code)", "Name (e.g. Claude Code)"), text: $newAgent).field()
            Button(t("Créer", "Create")) {
              run(t("autoriser un nouvel agent", "authorize a new agent")) { secret in
                freshToken = try await model.createAgentToken(password: secret, name: newAgent)
                newAgent = ""
              }
            }
            .buttonStyle(.pillSmall).disabled(busy || newAgent.trimmingCharacters(in: .whitespaces).isEmpty)
          }
        }
      }
    }
  }

  private var trustedCard: some View {
    Card {
      VStack(alignment: .leading, spacing: 12) {
        CardTitle(t("Destinataires de confiance", "Trusted recipients"), info: t("L'agent peut les payer sans vous, dans les limites. Un destinataire s'ajoute ici, ou en approuvant une demande avec « Approuver et faire confiance ».", "The agent can pay them without you, within the limits. Add a recipient here, or by approving a request with “Approve and trust”."))
        if agent.trusted.isEmpty {
          Text(t("Aucun : chaque paiement demandera votre accord.", "None: every payment will ask for your approval.")).caption()
        }
        ForEach(agent.trusted, id: \.self) { address in
          HStack(spacing: 10) {
            VStack(alignment: .leading, spacing: 1) {
              if let name = model.contactName(address) { Text(name).font(.system(size: 14, weight: .medium)) }
              Text(address).font(.system(size: 12, design: .monospaced)).foregroundStyle(Theme.secondary).lineLimit(1).truncationMode(.middle)
            }
            Spacer(minLength: 8)
            Button { Task { await model.untrustRecipient(address) } } label: { Image(systemName: "trash") }
              .buttonStyle(.plain).foregroundStyle(Theme.secondary).help(t("Retirer ce destinataire", "Remove this recipient"))
          }
        }
        HStack(spacing: 10) {
          TextField(t("Adresse Monero", "Monero address"), text: $newTrusted).font(.system(size: 13, design: .monospaced)).field()
          Button(t("Ajouter", "Add")) {
            run(t("faire confiance à un destinataire pour les agents", "trust a recipient for agents")) { secret in
              try await model.trustRecipient(password: secret, address: newTrusted.trimmingCharacters(in: .whitespacesAndNewlines))
              newTrusted = ""
            }
          }
          .buttonStyle(.pillSmall).disabled(busy || newTrusted.isEmpty)
        }
      }
    }
  }

  /// Chemin de la commande livrée dans l'app.
  private var mxmrPath: String? { Bundle.main.url(forAuxiliaryExecutable: "mxmr")?.path }

  private var commandCard: some View {
    Card {
      VStack(alignment: .leading, spacing: 12) {
        CardTitle(t("Commande mxmr", "The mxmr command"), info: t("mxmr est livrée dans l'app. La première commande la rend disponible dans le terminal ; la seconde installe le skill qui apprend à Claude Code à s'en servir. mxmr ne détient aucune clé : elle parle à l'app, sur ce Mac seulement.", "mxmr ships inside the app. The first command makes it available in the terminal; the second installs the skill that teaches Claude Code to use it. mxmr holds no keys: it talks to the app, on this Mac only."))
        if let mxmrPath {
          commandRow("install", "mkdir -p ~/.local/bin && ln -sf '\(mxmrPath)' ~/.local/bin/mxmr")
          commandRow("skill", "mxmr skill install")
          Text(t("~/.local/bin doit être dans votre PATH.", "~/.local/bin must be in your PATH.")).caption()
        } else {
          Text(t("La commande n'est pas dans ce build : cargo build --release -p mxmr.", "The command is not in this build: cargo build --release -p mxmr.")).caption()
        }
      }
    }
  }

  private func commandRow(_ key: String, _ command: String) -> some View {
    HStack(spacing: 10) {
      Text(command).font(.system(size: 11, design: .monospaced)).foregroundStyle(Theme.secondary).lineLimit(1).truncationMode(.middle)
      Spacer(minLength: 6)
      Button(copied == key ? t("Copiée", "Copied") : t("Copier", "Copy")) {
        copyToClipboard(command)
        copied = key
      }
      .buttonStyle(.pillSmall)
    }
  }
}
