import SwiftUI

// MARK: Carnet d'adresses

struct ContactsView: View {
  @EnvironmentObject var model: AppModel
  @State private var name = ""
  @State private var address = ""
  @State private var error: String?
  @State private var copied: String?

  var body: some View {
    HStack(alignment: .top, spacing: 18) {
      Card(padding: 8) {
        VStack(alignment: .leading, spacing: 0) {
          Text(t("Contacts", "Contacts")).font(.system(size: 15, weight: .medium))
            .padding(.horizontal, 12).padding(.top, 10).padding(.bottom, 6)
          if model.contacts.isEmpty {
            VStack(spacing: 8) {
              Image(systemName: "person.crop.circle.badge.plus").font(.system(size: 24)).foregroundStyle(Theme.tertiary)
              Text(t("Aucun contact", "No contacts yet")).font(.system(size: 15, weight: .medium))
              Text(t("Ajoutez les adresses que vous payez souvent : elles se choisissent ensuite par leur nom dans « Envoyer ».", "Add the addresses you pay often: you then pick them by name in “Send”."))
                .font(.system(size: 13)).foregroundStyle(Theme.secondary).multilineTextAlignment(.center)
            }
            .frame(maxWidth: .infinity).padding(.vertical, 40).padding(.horizontal, 20)
          } else {
            ForEach(model.contacts) { contact in
              HStack(spacing: 12) {
                Text(String(contact.name.prefix(1)).uppercased()).font(.system(size: 14, weight: .semibold))
                  .frame(width: 34, height: 34).background(Theme.control, in: Circle())
                VStack(alignment: .leading, spacing: 2) {
                  Text(contact.name).font(.system(size: 14, weight: .medium))
                  Text(contact.address).font(.system(size: 12, design: .monospaced)).foregroundStyle(Theme.secondary)
                    .lineLimit(1).truncationMode(.middle)
                }
                Spacer(minLength: 8)
                Button(copied == contact.address ? t("Copiée", "Copied") : t("Copier", "Copy")) {
                  copyToClipboard(contact.address)
                  copied = contact.address
                }
                .buttonStyle(.pillSmall)
                Button { Task { await model.deleteContact(contact.address) } } label: { Image(systemName: "trash") }
                  .buttonStyle(.plain).foregroundStyle(Theme.secondary).help(t("Supprimer ce contact", "Delete this contact"))
              }
              .padding(.vertical, 9).padding(.horizontal, 12)
            }
          }
        }
      }
      Card {
        VStack(alignment: .leading, spacing: 12) {
          Text(t("Nouveau contact", "New contact")).font(.system(size: 15, weight: .medium))
          TextField(t("Nom", "Name"), text: $name).field()
          TextField(t("Adresse Monero", "Monero address"), text: $address, axis: .vertical)
            .lineLimit(2 ... 4).font(.system(size: 13, design: .monospaced)).field()
          ErrorText(text: error)
          Button(t("Ajouter", "Add")) { Task { await add() } }.buttonStyle(.pillSmallPrimary)
            .disabled(name.trimmingCharacters(in: .whitespaces).isEmpty || address.isEmpty)
          Text(t("Le carnet est enregistré dans le coffre chiffré : il n'est lisible qu'une fois le portefeuille déverrouillé. Une adresse déjà connue est simplement renommée.", "The address book is stored in the encrypted vault: it can only be read once the wallet is unlocked. A known address is simply renamed."))
            .caption()
        }
      }
      .frame(width: 340)
    }
  }

  private func add() async {
    let target = MoneroURI.parse(address)?.address ?? address
    do {
      try await model.saveContact(name: name, address: target.trimmingCharacters(in: .whitespacesAndNewlines))
      name = ""; address = ""; error = nil
    } catch { self.error = error.localizedDescription }
  }
}

// MARK: Hors ligne (lecture seule et signature sur une machine isolée)

struct OfflineView: View {
  @EnvironmentObject var model: AppModel
  @State private var password = ""
  @State private var message: String?
  @State private var error: String?
  @State private var review: Prepared?
  @State private var signPassword = ""
  @State private var busy = false

  var body: some View {
    VStack(alignment: .leading, spacing: 18) {
      Card {
        VStack(alignment: .leading, spacing: 8) {
          Text(t("Comment ça marche", "How it works")).font(.system(size: 15, weight: .medium))
          Text(t(
            "Les clés restent sur une machine sans réseau ; une autre, connectée, suit le solde en lecture seule. 1. Ici, exportez le fichier de lecture seule et ouvrez-le sur la machine connectée (Nouveau portefeuille → Lecture seule). 2. Là-bas, « Envoyer » produit un fichier à signer. 3. Ici, signez-le. 4. Là-bas, importez la transaction signée : elle part sur le réseau.",
            "The keys stay on a machine with no network; another, connected one follows the balance view-only. 1. Here, export the view-only file and open it on the connected machine (New wallet → View-only). 2. There, “Send” produces a file to sign. 3. Here, sign it. 4. There, import the signed transaction: it goes out to the network."))
            .caption()
        }
      }
      ErrorText(text: error)
      if let message {
        Label(message, systemImage: "checkmark.circle.fill").font(.system(size: 13)).foregroundStyle(Theme.good)
      }
      HStack(alignment: .top, spacing: 18) {
        if model.wallet.viewOnly { viewOnlySide } else { keySide }
      }
    }
  }

  /// Machine qui détient les clés.
  @ViewBuilder private var keySide: some View {
    VStack(spacing: 18) {
      Card {
        VStack(alignment: .leading, spacing: 12) {
          Text(t("Signer une transaction", "Sign a transaction")).font(.system(size: 15, weight: .medium))
          if let review {
            Text(t("Vous signez", "You are signing")).font(.system(size: 13)).foregroundStyle(Theme.secondary)
            AmountText(amount: review.amount, size: 30)
            ForEach(Array(review.dests.enumerated()), id: \.offset) { _, d in
              VStack(alignment: .leading, spacing: 2) {
                Text("\(amt(d.amount)) XMR → ").font(.system(size: 13)).foregroundStyle(Theme.secondary)
                Text(d.dest).font(.system(size: 12, design: .monospaced)).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
              }
            }
            Text(t("Frais : \(amt(review.fee)) XMR · monnaie rendue à ce portefeuille : \(amt(review.change ?? "0")) XMR", "Fee: \(amt(review.fee)) XMR · change back to this wallet: \(amt(review.change ?? "0")) XMR"))
              .caption()
            SecureField(t("Mot de passe", "Password"), text: $signPassword).field().onSubmit { Task { await sign() } }
            HStack(spacing: 10) {
              Button(busy ? "…" : t("Signer et enregistrer", "Sign and save")) { Task { await sign() } }
                .buttonStyle(.pillSmallPrimary).disabled(busy || signPassword.isEmpty)
              Button(t("Annuler", "Cancel")) {
                self.review = nil
                signPassword = ""
                Task { await model.offlineCancel() }
              }
              .buttonStyle(.pillSmall)
            }
            Text(t("Ces montants sont recalculés ici à partir du fichier, avec vos clés : c'est exactement ce qui sera signé, quoi qu'ait affiché l'autre machine.", "These amounts are recomputed here from the file, with your keys: this is exactly what will be signed, whatever the other machine displayed."))
              .caption()
          } else {
            Button(t("Ouvrir un fichier à signer…", "Open a file to sign…")) { Task { await openUnsigned() } }.buttonStyle(.pillSmall)
            Text(t("Le fichier vient de « Envoyer » sur la machine en lecture seule.", "The file comes from “Send” on the view-only machine.")).caption()
          }
        }
      }
      Card {
        VStack(alignment: .leading, spacing: 12) {
          Text(t("Images de clé", "Key images")).font(.system(size: 15, weight: .medium))
          Button(t("Calculer pour un fichier de sorties…", "Compute for an outputs file…")) { Task { await keyImages() } }
            .buttonStyle(.pillSmall).disabled(password.isEmpty)
          Text(t("La machine en lecture seule ne sait pas ce qui a déjà été dépensé. Elle exporte ses sorties ; ce fichier-ci lui renvoie de quoi reconnaître les dépenses. Le mot de passe ci-contre est requis.", "The view-only machine cannot tell what was already spent. It exports its outputs; this file gives it what it needs to recognise spends. The password on the right is required."))
            .caption()
        }
      }
    }
    Card {
      VStack(alignment: .leading, spacing: 12) {
        Text(t("Fichier de lecture seule", "View-only file")).font(.system(size: 15, weight: .medium))
        SecureField(t("Mot de passe", "Password"), text: $password).field()
        Button(t("Exporter…", "Export…")) { Task { await exportViewOnly() } }.buttonStyle(.pillSmall).disabled(password.isEmpty)
        Text(t("Ce fichier contient la clé de vue secrète : qui l'obtient voit tous vos paiements reçus et votre solde, sans pouvoir rien dépenser. Ne le donnez qu'à vos propres appareils.", "This file contains the secret view key: whoever gets it sees all your incoming payments and your balance, but cannot spend anything. Only give it to your own devices."))
          .caption()
      }
    }
    .frame(width: 340)
  }

  /// Machine connectée, en lecture seule.
  @ViewBuilder private var viewOnlySide: some View {
    Card {
      VStack(alignment: .leading, spacing: 12) {
        Text(t("Dépenses déjà faites", "Past spends")).font(.system(size: 15, weight: .medium))
        Button(t("1. Exporter mes sorties…", "1. Export my outputs…")) { Task { await exportOutputs() } }.buttonStyle(.pillSmall)
        Button(t("2. Importer les images de clé…", "2. Import key images…")) { Task { await importImages() } }.buttonStyle(.pillSmall)
        Text(t("Sans cela, un portefeuille en lecture seule compte comme disponibles des sorties déjà dépensées ailleurs. L'import relance un scan depuis la hauteur de départ.", "Without this, a view-only wallet counts outputs already spent elsewhere as available. The import restarts a scan from the starting height."))
          .caption()
      }
    }
    Card {
      VStack(alignment: .leading, spacing: 12) {
        Text(t("Envoyer", "Send")).font(.system(size: 15, weight: .medium))
        Text(t("Préparez l'envoi dans « Envoyer » : le fichier à signer s'enregistre là, et la transaction signée s'y importe.", "Prepare the payment in “Send”: the file to sign is saved there, and the signed transaction is imported there."))
          .caption()
      }
    }
    .frame(width: 340)
  }

  private func run(_ work: () async throws -> String?) async {
    busy = true
    defer { busy = false }
    do {
      message = try await work()
      error = nil
    } catch {
      self.error = error.localizedDescription
      message = nil
    }
  }

  private func exportViewOnly() async {
    await run {
      let file = try await model.exportViewOnly(password: password)
      password = ""
      return Files.save(file, name: "metalxmr-view-only.json") ? t("Fichier de lecture seule enregistré.", "View-only file saved.") : nil
    }
  }

  private func openUnsigned() async {
    guard let file = Files.open() else { return }
    await run {
      review = try await model.offlineReview(file: file)
      return nil
    }
  }

  private func sign() async {
    await run {
      let file = try await model.offlineSign(password: signPassword)
      signPassword = ""
      review = nil
      return Files.save(file, name: "metalxmr-signed.json")
        ? t("Transaction signée enregistrée : rapportez-la sur la machine connectée.", "Signed transaction saved: take it back to the connected machine.")
        : nil
    }
  }

  private func keyImages() async {
    guard let file = Files.open() else { return }
    await run {
      let out = try await model.keyImagesFor(file: file, password: password)
      password = ""
      return Files.save(out, name: "metalxmr-key-images.json") ? t("Images de clé enregistrées.", "Key images saved.") : nil
    }
  }

  private func exportOutputs() async {
    await run {
      let file = try await model.exportOutputs()
      return Files.save(file, name: "metalxmr-outputs.json") ? t("Sorties enregistrées.", "Outputs saved.") : nil
    }
  }

  private func importImages() async {
    guard let file = Files.open() else { return }
    await run {
      let count = try await model.importKeyImages(file: file)
      return t("\(count) images de clé importées, rescan en cours.", "\(count) key images imported, rescanning.")
    }
  }
}

// MARK: Minage (graphique, gains, planification, mesure)

/// Courbe du hashrate sur la dernière heure.
struct HashChart: View {
  let samples: [Double]

  var body: some View {
    GeometryReader { geo in
      let top = max(samples.max() ?? 1, 1) * 1.1
      let step = samples.count > 1 ? geo.size.width / CGFloat(samples.count - 1) : 0
      let point = { (i: Int) in CGPoint(x: CGFloat(i) * step, y: geo.size.height * (1 - CGFloat(samples[i] / top))) }
      if samples.count > 1 {
        Path { path in
          path.move(to: CGPoint(x: 0, y: geo.size.height))
          for i in samples.indices { path.addLine(to: point(i)) }
          path.addLine(to: CGPoint(x: geo.size.width, y: geo.size.height))
          path.closeSubpath()
        }
        .fill(LinearGradient(colors: [Theme.good.opacity(0.28), Theme.good.opacity(0.02)], startPoint: .top, endPoint: .bottom))
        Path { path in
          path.move(to: point(0))
          for i in samples.indices.dropFirst() { path.addLine(to: point(i)) }
        }
        .stroke(Theme.good, style: StrokeStyle(lineWidth: 1.6, lineJoin: .round))
      }
    }
    .frame(height: 90)
    .accessibilityLabel(t("Courbe du hashrate", "Hashrate chart"))
  }
}

struct MiningStatsCard: View {
  @EnvironmentObject var model: AppModel

  private func xmr(_ value: Double) -> String {
    String(format: "%.6f", locale: L10n.locale, value)
  }

  var body: some View {
    let earned = model.miningEarnings
    let rate = model.miner.running ? model.miner.hashrate60 : (model.hashHistory.last ?? 0)
    Card {
      VStack(alignment: .leading, spacing: 14) {
        HStack {
          Text(t("Hashrate et gains", "Hashrate and earnings")).font(.system(size: 15, weight: .medium))
          Spacer()
          if model.hashHistory.count > 1 {
            Text(t("dernière heure", "last hour")).font(.system(size: 12)).foregroundStyle(Theme.tertiary)
          }
        }
        if model.hashHistory.count > 1 {
          HashChart(samples: model.hashHistory)
        }
        HStack(alignment: .top, spacing: 28) {
          stat(t("Estimation par jour", "Estimate per day"), model.expectedPerDay(hashrate: rate).map { "\(xmr($0)) XMR" } ?? "—",
               sub: model.expectedPerDay(hashrate: rate).flatMap { model.fiatText(String($0)) })
          stat(t("Reçu en 7 jours", "Received in 7 days"), "\(xmr(earned.week)) XMR", sub: model.fiatText(String(earned.week)))
          stat(t("Reçu au total", "Received in total"), "\(xmr(earned.total)) XMR",
               sub: t("\(earned.count) paiements", "\(earned.count) payouts"))
        }
        Text(t(
          "L'estimation est une moyenne à long terme, calculée avec la difficulté du réseau et la récompense de bloc actuelles. Avec P2Pool les paiements arrivent par à-coups : plusieurs jours peuvent passer sans rien. Les montants reçus sont les récompenses de minage vues par ce portefeuille.",
          "The estimate is a long-run average, computed from the current network difficulty and block reward. With P2Pool payouts come in bursts: several days can go by with nothing. Amounts received are the mining rewards this wallet has seen."))
          .caption()
      }
    }
  }

  private func stat(_ label: String, _ value: String, sub: String? = nil) -> some View {
    VStack(alignment: .leading, spacing: 4) {
      Text(label).font(.system(size: 12)).foregroundStyle(Theme.secondary)
      Text(value).font(.system(size: 16, weight: .medium)).monospacedDigit()
      if let sub { Text(sub).font(.system(size: 12)).foregroundStyle(Theme.tertiary) }
    }
  }
}

struct MiningScheduleCard: View {
  @EnvironmentObject var model: AppModel

  private var hours: [(Int, String)] { [0, 6, 7, 8, 18, 20, 22, 23].map { ($0, t("\($0) h", "\($0):00")) } }

  var body: some View {
    Card {
      VStack(alignment: .leading, spacing: 12) {
        Text(t("Quand miner", "When to mine")).font(.system(size: 15, weight: .medium))
        Toggle(isOn: $model.scheduleOn) { Text(t("Seulement sur une plage horaire", "Only during set hours")).font(.system(size: 14)) }
          .toggleStyle(.switch).tint(Theme.good)
        if model.scheduleOn {
          HStack(spacing: 10) {
            Text(t("De", "From")).font(.system(size: 13)).foregroundStyle(Theme.secondary)
            Picker("", selection: $model.scheduleStart) { ForEach(0 ..< 24, id: \.self) { Text(t("\($0) h", "\($0):00")).tag($0) } }
              .labelsHidden().frame(width: 90)
            Text(t("à", "to")).font(.system(size: 13)).foregroundStyle(Theme.secondary)
            Picker("", selection: $model.scheduleEnd) { ForEach(0 ..< 24, id: \.self) { Text(t("\($0) h", "\($0):00")).tag($0) } }
              .labelsHidden().frame(width: 90)
          }
        }
        Toggle(isOn: $model.idleOnly) { Text(t("Seulement quand le Mac est inactif", "Only when the Mac is idle")).font(.system(size: 14)) }
          .toggleStyle(.switch).tint(Theme.good)
        Toggle(isOn: $model.strictThermal) { Text(t("Silencieux : pause dès que le Mac tiédit", "Quiet: pause as soon as the Mac warms up")).font(.system(size: 14)) }
          .toggleStyle(.switch).tint(Theme.good)
        Divider().overlay(Color.white.opacity(0.08))
        Toggle(isOn: $model.mineAtLaunch) { Text(t("Miner dès le lancement de l'app", "Start mining when the app launches")).font(.system(size: 14)) }
          .toggleStyle(.switch).tint(Theme.good)
        Toggle(isOn: Binding(get: { model.launchAtLogin }, set: { model.setLaunchAtLogin($0) })) {
          Text(t("Ouvrir MetalXMR à l'ouverture de session", "Open MetalXMR at login")).font(.system(size: 14))
        }
        .toggleStyle(.switch).tint(Theme.good)
        ErrorText(text: model.loginItemError)
        Text(t(
          "Hors plage, le minage reste lancé mais suspendu, et reprend seul. Miner au lancement garde l'adresse principale du portefeuille en clair dans les réglages de l'app (elle est déjà publique sur la sidechain P2Pool) ; le portefeuille, lui, reste verrouillé.",
          "Outside the set hours mining stays started but paused, and resumes by itself. Mining at launch keeps the wallet's main address unencrypted in the app's settings (it is already public on the P2Pool sidechain); the wallet itself stays locked."))
          .caption()
      }
    }
  }
}

struct BenchCard: View {
  @EnvironmentObject var model: AppModel

  var body: some View {
    Card {
      VStack(alignment: .leading, spacing: 12) {
        Text(t("Mesure sur ce Mac", "Benchmark on this Mac")).font(.system(size: 15, weight: .medium))
        if !model.bench.isEmpty {
          HStack(alignment: .top, spacing: 24) {
            ForEach([("eco", t("Éco", "Eco")), ("balanced", t("Équilibré", "Balanced")), ("max", "Maximum")], id: \.0) { key, name in
              VStack(alignment: .leading, spacing: 4) {
                Text(name).font(.system(size: 12)).foregroundStyle(Theme.secondary)
                Text("\(Int(model.bench[key] ?? 0)) H/s").font(.system(size: 16, weight: .medium)).monospacedDigit()
              }
            }
          }
        }
        ErrorText(text: model.benchError)
        Button(model.benchBusy ? t("Mesure en cours (~25 s)…", "Measuring (~25 s)…") : t("Mesurer les trois profils", "Measure the three profiles")) {
          Task { await model.runBench() }
        }
        .buttonStyle(.pillSmall).disabled(model.benchBusy || model.miner.running)
        Text(t("Construit le dataset RandomX (2 Gio) puis mesure chaque profil pendant 4 s, sans pool ni réseau. Le minage doit être arrêté.", "Builds the RandomX dataset (2 GiB) then measures each profile for 4 s, with no pool and no network. Mining must be stopped."))
          .caption()
      }
    }
  }
}

// MARK: Réglages (nœuds, portefeuilles, confidentialité)

struct NodesCard: View {
  @EnvironmentObject var model: AppModel
  @State private var node = ""
  @State private var error: String?
  @State private var busy = false

  private var listed: [String] { model.usesDefaultNodes ? (Nodes.defaults[model.net] ?? []) : model.nodeCandidates }

  var body: some View {
    Card {
      VStack(alignment: .leading, spacing: 12) {
        HStack {
          Text(t("Nœud Monero", "Monero node")).font(.system(size: 15, weight: .medium))
          Spacer()
          Button(t("Mesurer", "Measure")) { for url in listed { Task { await model.pingNode(url) } } }
            .buttonStyle(.plain).font(.system(size: 12)).foregroundStyle(Theme.secondary)
            .help(t("Temps de réponse de chaque nœud à travers Tor", "Response time of each node through Tor"))
        }
        ForEach(listed, id: \.self) { url in
          HStack(spacing: 10) {
            Image(systemName: url == model.nodeURL ? "checkmark.circle.fill" : "circle")
              .foregroundStyle(url == model.nodeURL ? Theme.good : Theme.tertiary)
            Text(url).font(.system(size: 12, design: .monospaced)).foregroundStyle(Theme.secondary).lineLimit(1).truncationMode(.middle)
            Spacer(minLength: 6)
            if let latency = model.nodeLatency[url] {
              Text(latency).font(.system(size: 12).monospacedDigit()).foregroundStyle(Theme.tertiary)
            }
            if !model.usesDefaultNodes {
              Button(t("Utiliser", "Use")) { Task { await use(url) } }.buttonStyle(.plain).font(.system(size: 12))
                .disabled(busy || url == model.nodeURL)
              Button { model.removeFavoriteNode(url) } label: { Image(systemName: "minus.circle") }
                .buttonStyle(.plain).foregroundStyle(Theme.secondary).help(t("Retirer ce nœud", "Remove this node"))
            }
          }
        }
        HStack(spacing: 10) {
          TextField(t("http://….onion:18081 ou https://…", "http://….onion:18081 or https://…"), text: $node).field()
          Button(busy ? "…" : t("Ajouter", "Add")) { Task { await add() } }.buttonStyle(.pillSmall)
            .disabled(busy || node.trimmingCharacters(in: .whitespaces).isEmpty)
        }
        ErrorText(text: error)
        Text(model.usesDefaultNodes
          ? t("Nœuds publics par défaut. Ajoutez le vôtre (ou une adresse .onion) pour ne plus dépendre d'eux : dès qu'un nœud est ajouté, les nœuds publics ne sont plus utilisés.", "Default public nodes. Add your own (or a .onion address) to stop depending on them: as soon as one node is added, public nodes are no longer used.")
          : t("Vos nœuds sont essayés dans l'ordre ; si celui en cours ne répond plus trois fois de suite, l'app passe au suivant. Retirez-les tous pour revenir aux nœuds publics.", "Your nodes are tried in order; if the current one fails three times in a row, the app moves to the next. Remove them all to go back to the public nodes."))
          .caption()
        Text(t("Le nœud ne voit jamais vos clés ni vos montants, et Tor lui cache votre adresse IP. Les connexions en clair hors .onion sont refusées.", "The node never sees your keys or amounts, and Tor hides your IP address from it. Cleartext connections outside .onion are refused."))
          .caption()
      }
    }
  }

  /// Ajoute un nœud après avoir vérifié qu'il répond, et s'y connecte.
  private func add() async {
    busy = true
    defer { busy = false }
    let url = node.trimmingCharacters(in: .whitespacesAndNewlines)
    do {
      try await model.connectNode(only: url)
      model.addFavoriteNode(url)
      model.customNode = url
      node = ""
      error = nil
    } catch { self.error = error.localizedDescription }
  }

  private func use(_ url: String) async {
    busy = true
    defer { busy = false }
    do {
      try await model.connectNode(only: url)
      model.customNode = url
      error = nil
    } catch { self.error = error.localizedDescription }
  }
}

struct WalletsCard: View {
  @EnvironmentObject var model: AppModel
  @State private var name = ""

  private var slug: String { AppModel.walletSlug(name) }

  var body: some View {
    Card {
      VStack(alignment: .leading, spacing: 12) {
        Text(t("Portefeuilles", "Wallets")).font(.system(size: 15, weight: .medium))
        ForEach(model.walletNames, id: \.self) { wallet in
          HStack(spacing: 10) {
            Image(systemName: wallet == model.walletName ? "checkmark.circle.fill" : "circle")
              .foregroundStyle(wallet == model.walletName ? Theme.good : Theme.tertiary)
            Text(model.walletTitle(wallet)).font(.system(size: 14, weight: .medium))
            Spacer()
            if wallet != model.walletName {
              Button(t("Ouvrir", "Open")) { Task { await model.switchWallet(wallet) } }.buttonStyle(.pillSmall)
            }
          }
        }
        HStack(spacing: 10) {
          TextField(t("Nom du nouveau portefeuille", "New wallet name"), text: $name).field()
          Button(t("Créer", "Create")) { Task { await model.switchWallet(slug) } }.buttonStyle(.pillSmall)
            .disabled(slug.isEmpty || model.walletNames.contains(slug))
        }
        Text(t("Chaque portefeuille a sa phrase secrète, son mot de passe et son coffre. En ouvrir un autre verrouille celui-ci. « Créer » ouvre l'écran de création, où l'on peut aussi restaurer 25 mots ou suivre un portefeuille en lecture seule.", "Each wallet has its own secret phrase, password and vault. Opening another one locks this one. “Create” opens the creation screen, where you can also restore 25 words or follow a wallet view-only."))
          .caption()
      }
    }
  }
}

struct PrivacyCard: View {
  @EnvironmentObject var model: AppModel
  @AppStorage("menuBar") private var menuBar = true

  var body: some View {
    Card {
      VStack(alignment: .leading, spacing: 12) {
        Text(t("Sécurité et confort", "Security and comfort")).font(.system(size: 15, weight: .medium))
        Toggle(isOn: $model.powCheck) { Text(t("Vérifier la preuve de travail des blocs", "Verify the blocks' proof of work")).font(.system(size: 14)) }
          .toggleStyle(.switch).tint(Theme.good)
        Text(t("Sur mainnet, chaque bloc qui contient un paiement pour vous (et un bloc au hasard par lot) doit porter un vrai travail de minage, vérifié sur ce Mac. Un nœud ne peut alors plus inventer un paiement sans sacrifier un bloc entier. Ne vérifie pas les transactions elles-mêmes : votre propre nœud reste la meilleure garantie.", "On mainnet, every block that contains a payment to you (and one random block per batch) must carry real mining work, verified on this Mac. A node can then no longer make up a payment without sacrificing a whole block. It does not verify the transactions themselves: your own node remains the best guarantee."))
          .caption()
        Toggle(isOn: $model.syncWhileLocked) { Text(t("Synchroniser pendant le verrouillage", "Keep syncing while locked")).font(.system(size: 14)) }
          .toggleStyle(.switch).tint(Theme.good)
        Text(t("Le solde est à jour dès le déverrouillage. En échange, la clé de vue (qui lit les paiements reçus, sans pouvoir dépenser) reste en mémoire quand l'app est verrouillée ; la clé de dépense et le mot de passe, eux, sont toujours effacés.", "The balance is up to date as soon as you unlock. In exchange, the view key (which reads incoming payments, and cannot spend) stays in memory while the app is locked; the spend key and the password are still wiped."))
          .caption()
        Toggle(isOn: $model.notifications) { Text(t("Notifications (paiement reçu, part trouvée)", "Notifications (payment received, share found)")).font(.system(size: 14)) }
          .toggleStyle(.switch).tint(Theme.good)
        Toggle(isOn: $menuBar) { Text(t("Icône dans la barre de menus", "Menu bar icon")).font(.system(size: 14)) }
          .toggleStyle(.switch).tint(Theme.good)
        Divider().overlay(Color.white.opacity(0.08))
        Text(t("Valeur en monnaie courante", "Value in fiat currency")).font(.system(size: 14))
        Segments(selection: $model.fiat, options: [("off", t("Aucune", "None")), ("eur", "EUR"), ("usd", "USD")])
        Text(t("Désactivé par défaut. Activé, l'app demande le cours XMR à Kraken toutes les dix minutes, via Tor, sur des circuits à part : la requête ne contient ni adresse ni montant. Affiché sur mainnet seulement.", "Off by default. When on, the app asks Kraken for the XMR price every ten minutes, through Tor, on separate circuits: the request contains no address and no amount. Shown on mainnet only."))
          .caption()
      }
    }
  }
}

// MARK: Barre de menus

struct MenuBarView: View {
  @EnvironmentObject var model: AppModel
  @Environment(\.openWindow) private var openWindow

  var body: some View {
    Text(model.miner.running ? "\(Int(model.miner.hashrate10)) H/s · \(model.minerStatusText)" : t("Minage à l'arrêt", "Mining stopped"))
    if model.phase == .ready {
      Text(t("Solde : \(amt(model.wallet.balance)) XMR", "Balance: \(amt(model.wallet.balance)) XMR"))
    } else if model.watching, model.watchReceived != "0" {
      Text(t("Reçu pendant le verrouillage : \(amt(model.watchReceived)) XMR", "Received while locked: \(amt(model.watchReceived)) XMR"))
    }
    Divider()
    Button(model.miner.running ? t("Arrêter le minage", "Stop mining") : t("Démarrer le minage", "Start mining")) {
      Task { model.miner.running ? await model.stopMiner() : await model.startMiner() }
    }
    .disabled(model.offline)
    Button(t("Verrouiller", "Lock")) { Task { await model.lock() } }.disabled(model.phase != .ready)
    Divider()
    Button(t("Ouvrir MetalXMR", "Open MetalXMR")) {
      openWindow(id: "main")
      NSApp.activate(ignoringOtherApps: true)
    }
    Button(t("Quitter", "Quit")) { NSApp.terminate(nil) }
  }
}

// MARK: Restaurer en lecture seule (écran d'accueil)

struct ViewOnlyRestoreForm: View {
  @EnvironmentObject var model: AppModel
  @Binding var password: String
  let passwordValid: Bool
  let done: () -> Void
  @State private var file: String?
  @State private var address = ""
  @State private var viewKey = ""
  @State private var height = ""
  @State private var busy = false
  @State private var error: String?

  var body: some View {
    VStack(alignment: .leading, spacing: 14) {
      HStack(spacing: 10) {
        Button(file == nil ? t("Choisir le fichier de lecture seule…", "Choose the view-only file…") : t("Fichier chargé", "File loaded")) {
          file = Files.open() ?? file
        }
        .buttonStyle(.pillSmall)
        if file != nil { Button(t("Retirer", "Remove")) { file = nil }.buttonStyle(.plain).font(.system(size: 13)) }
      }
      if file == nil {
        Text(t("Ou, depuis un autre logiciel : l'adresse principale et la clé de vue secrète.", "Or, from other software: the primary address and the secret view key.")).caption()
        TextField(t("Adresse principale", "Primary address"), text: $address, axis: .vertical)
          .lineLimit(2 ... 3).font(.system(size: 13, design: .monospaced)).field()
        TextField(t("Clé de vue secrète (64 caractères)", "Secret view key (64 characters)"), text: $viewKey)
          .font(.system(size: 13, design: .monospaced)).field().autocorrectionDisabled()
        TextField(t("Hauteur de bloc de création (optionnel)", "Creation block height (optional)"), text: $height).field()
      }
      ErrorText(text: error)
      Button(busy ? t("Ouverture…", "Opening…") : t("Suivre ce portefeuille", "Follow this wallet")) { Task { await restore() } }
        .buttonStyle(.pill)
        .disabled(!passwordValid || busy || (file == nil && (address.isEmpty || viewKey.count != 64)))
    }
  }

  private func restore() async {
    busy = true
    defer { busy = false }
    do {
      try await model.restoreViewOnly(
        file: file, address: address.trimmingCharacters(in: .whitespacesAndNewlines),
        viewKey: viewKey.trimmingCharacters(in: .whitespaces), height: Int(height) ?? 0, password: password)
      done()
    } catch { self.error = error.localizedDescription }
  }
}
