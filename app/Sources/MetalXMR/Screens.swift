import CoreImage.CIFilterBuiltins
import SwiftUI

// MARK: Recevoir

struct ReceiveView: View {
  @EnvironmentObject var model: AppModel
  @State private var selected = 0
  @State private var copied = false

  private var current: String {
    model.addresses.first { $0.index == selected }?.address ?? model.wallet.address
  }

  var body: some View {
    HStack(alignment: .top, spacing: 18) {
      GlowCard {
        VStack(spacing: 16) {
          if let image = qr(current) {
            Image(nsImage: image).interpolation(.none).resizable().frame(width: 220, height: 220)
              .padding(14).background(.white, in: RoundedRectangle(cornerRadius: 22, style: .continuous))
          }
          Text(selected == 0 ? t("Adresse principale", "Primary address") : t("Sous-adresse n° \(selected)", "Subaddress #\(selected)"))
            .font(.system(size: 15, weight: .medium))
          Text(current)
            .font(.system(size: 12, design: .monospaced)).foregroundStyle(Theme.secondary)
            .multilineTextAlignment(.center).textSelection(.enabled)
            .fixedSize(horizontal: false, vertical: true)
          Button(copied ? t("Adresse copiée", "Address copied") : t("Copier l'adresse", "Copy address")) {
            copyToClipboard(current)
            copied = true
            Task { try? await Task.sleep(for: .seconds(2)); copied = false }
          }
          .buttonStyle(.pill)
        }
        .frame(maxWidth: .infinity)
      }
      .frame(width: 360)

      VStack(alignment: .leading, spacing: 14) {
        Card(padding: 8) {
          VStack(alignment: .leading, spacing: 0) {
            HStack {
              Text(t("Vos adresses", "Your addresses")).font(.system(size: 15, weight: .medium))
              Spacer()
              Button {
                Task {
                  await model.newSubaddress()
                  selected = model.addresses.last?.index ?? 0
                }
              } label: { Label(t("Nouvelle", "New"), systemImage: "plus") }
              .buttonStyle(.pillSmall)
            }
            .padding(.horizontal, 12).padding(.top, 8).padding(.bottom, 6)
            ForEach(model.addresses, id: \.index) { item in
              Button { selected = item.index } label: {
                HStack(spacing: 12) {
                  Image(systemName: selected == item.index ? "checkmark.circle.fill" : "circle")
                    .foregroundStyle(selected == item.index ? Color.white : Theme.tertiary)
                  Text(item.index == 0 ? t("Principale", "Primary") : t("n° \(item.index)", "#\(item.index)")).font(.system(size: 14, weight: .medium))
                    .frame(width: 84, alignment: .leading)
                  Text(item.address).font(.system(size: 12, design: .monospaced)).foregroundStyle(Theme.secondary)
                    .lineLimit(1).truncationMode(.middle)
                  Spacer(minLength: 0)
                }
                .padding(.vertical, 10).padding(.horizontal, 12)
                .background(selected == item.index ? Color.white.opacity(0.06) : .clear, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                .contentShape(Rectangle())
              }
              .buttonStyle(.plain)
            }
          }
        }
        Text(t("Donnez une sous-adresse différente à chaque payeur : ils ne peuvent ni les relier entre elles, ni remonter à votre adresse principale.", "Give each payer a different subaddress: they can neither link them together nor trace them back to your primary address."))
          .caption().padding(.horizontal, 8)
      }
    }
  }

  private func qr(_ text: String) -> NSImage? {
    guard !text.isEmpty else { return nil }
    let filter = CIFilter.qrCodeGenerator()
    filter.message = Data("monero:\(text)".utf8)
    filter.correctionLevel = "M"
    guard let output = filter.outputImage?.transformed(by: CGAffineTransform(scaleX: 8, y: 8)) else { return nil }
    let rep = NSCIImageRep(ciImage: output)
    let image = NSImage(size: rep.size)
    image.addRepresentation(rep)
    return image
  }
}

// MARK: Envoyer

struct SendView: View {
  @EnvironmentObject var model: AppModel
  @State private var dest = ""
  @State private var amount = ""
  @State private var priority = "normal"
  @State private var busy = false
  @State private var error: String?
  @State private var prepared: Prepared?
  @State private var sentTx: String?
  /// Mot de passe retapé pour signer (quand Touch ID n'est pas utilisé).
  @State private var sendPassword = ""
  @State private var askPassword = false

  private var signWithTouchID: Bool { model.touchIDReady && !askPassword }

  var body: some View {
    HStack(alignment: .top, spacing: 18) {
      form
      VStack(alignment: .leading, spacing: 14) {
        if let prepared {
          confirmation(prepared)
        } else if let sentTx {
          Card {
            VStack(alignment: .leading, spacing: 8) {
              Label(t("Transaction diffusée", "Transaction broadcast"), systemImage: "checkmark.circle.fill")
                .font(.system(size: 15, weight: .medium)).foregroundStyle(Theme.good)
              Text(sentTx).font(.system(size: 12, design: .monospaced)).foregroundStyle(Theme.secondary)
                .textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
              Text(t("Elle apparaîtra dans l'activité, puis se confirmera en 20 minutes environ.", "It will show up in your activity, then confirm in about 20 minutes.")).caption()
            }
          }
        } else {
          Card {
            VStack(alignment: .leading, spacing: 10) {
              Text(t("Récapitulatif", "Summary")).font(.system(size: 15, weight: .medium))
              Text(t("Renseignez le destinataire et le montant, puis « Continuer » : les frais exacts s'affichent ici avant toute signature.", "Enter the recipient and the amount, then “Continue”: the exact fee is shown here before anything is signed."))
                .caption()
            }
          }
        }
        Text(t("Une transaction Monero est irréversible. Vérifiez l'adresse caractère par caractère : un logiciel malveillant peut remplacer une adresse copiée.", "Monero transactions cannot be reversed. Check the address character by character: malware can swap a copied address."))
          .caption().padding(.horizontal, 8)
      }
      .frame(width: 340)
    }
  }

  private var form: some View {
    Card {
      VStack(alignment: .leading, spacing: 14) {
        Text("Destinataire").font(.system(size: 13)).foregroundStyle(Theme.secondary)
        TextField(t("Adresse Monero", "Monero address"), text: $dest, axis: .vertical)
          .lineLimit(2 ... 4).font(.system(size: 13, design: .monospaced)).field()
        HStack {
          Text(t("Montant", "Amount")).font(.system(size: 13)).foregroundStyle(Theme.secondary)
          Spacer()
          Text(t("Disponible : \(amt(model.wallet.unlocked)) XMR", "Available: \(amt(model.wallet.unlocked)) XMR")).font(.system(size: 12)).foregroundStyle(Theme.tertiary)
        }
        HStack(spacing: 10) {
          TextField(t("0,0", "0.0"), text: $amount).field()
          Button(t("Tout", "All")) { amount = "tout" }.buttonStyle(.pillSmall)
        }
        Text("Frais de réseau").font(.system(size: 13)).foregroundStyle(Theme.secondary)
        Segments(selection: $priority, options: [("low", t("Lent", "Slow")), ("normal", "Normal"), ("high", t("Rapide", "Fast")), ("urgent", "Urgent")])
        if prepared == nil { ErrorText(text: error) }
        HStack {
          Spacer()
          Button(busy && prepared == nil ? t("Préparation…", "Preparing…") : t("Continuer", "Continue")) { Task { await prepare() } }
            .buttonStyle(.pillSmallPrimary)
            .keyboardShortcut(.defaultAction)
            .disabled(busy || prepared != nil || dest.isEmpty || amount.isEmpty)
        }
      }
      .disabled(prepared != nil)
    }
  }

  private func confirmation(_ p: Prepared) -> some View {
    GlowCard {
      VStack(alignment: .leading, spacing: 14) {
        Text(t("Vous envoyez", "You are sending")).font(.system(size: 13)).foregroundStyle(Theme.secondary)
        AmountText(amount: p.amount, size: 34)
        line(t("Destinataire", "Recipient"), p.dest, mono: true)
        line(t("Frais de réseau", "Network fee"), "\(amt(p.fee)) XMR")
        Divider().overlay(Color.white.opacity(0.1))
        line(t("Total débité", "Total debited"), "\(amt(p.total)) XMR")
        // Signer exige l'empreinte ou le mot de passe : un Mac laissé déverrouillé ne suffit pas.
        if signWithTouchID {
          Button { Task { await commit() } } label: {
            Label(busy ? t("Envoi…", "Sending…") : t("Confirmer avec Touch ID", "Confirm with Touch ID"), systemImage: "touchid")
          }
          .buttonStyle(.pill).disabled(busy)
          Button(t("Utiliser le mot de passe", "Use password")) { askPassword = true }
            .buttonStyle(.plain).font(.system(size: 13)).foregroundStyle(Theme.secondary).disabled(busy)
        } else {
          SecureField(t("Mot de passe", "Password"), text: $sendPassword).field().onSubmit { Task { await commit() } }
          Button(busy ? t("Envoi…", "Sending…") : t("Confirmer l'envoi", "Confirm and send")) { Task { await commit() } }
            .buttonStyle(.pill).disabled(busy || sendPassword.isEmpty)
        }
        ErrorText(text: error)
        Button(t("Annuler", "Cancel")) {
          prepared = nil
          sendPassword = ""; askPassword = false; error = nil
          Task { await model.cancelSend() }
        }
        .buttonStyle(.pillSecondary).disabled(busy)
      }
    }
  }

  private func line(_ label: String, _ value: String, mono: Bool = false) -> some View {
    VStack(alignment: .leading, spacing: 3) {
      Text(label).font(.system(size: 13)).foregroundStyle(Theme.secondary)
      Text(value).font(mono ? .system(size: 13, design: .monospaced) : .system(size: 16, weight: .medium))
        .textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
    }
  }

  private func prepare() async {
    busy = true
    defer { busy = false }
    sentTx = nil
    // Accepte la virgule française ; « tout » vide le solde disponible.
    let cleaned = amount.trimmingCharacters(in: .whitespaces).lowercased().replacingOccurrences(of: ",", with: ".")
    let value = (cleaned == "tout" || cleaned == "all") ? "all" : cleaned
    do {
      prepared = try await model.prepareSend(
        dest: dest.trimmingCharacters(in: .whitespacesAndNewlines), amount: value, priority: priority)
      error = nil
    } catch { self.error = error.localizedDescription }
  }

  private func commit() async {
    guard !busy else { return }
    busy = true
    defer { busy = false }
    do {
      let password: String
      if signWithTouchID {
        // nil : l'utilisateur a annulé la demande d'empreinte, rien n'est envoyé.
        guard let fromTouchID = try await model.passwordFromTouchID(
          reason: t("confirmer l'envoi de \(amt(prepared?.total ?? "")) XMR", "confirm sending \(amt(prepared?.total ?? "")) XMR"))
        else { return }
        password = fromTouchID
      } else {
        guard !sendPassword.isEmpty else { return }
        password = sendPassword
        sendPassword = ""
      }
      sentTx = try await model.commitSend(password: password)
      prepared = nil
      dest = ""; amount = ""; error = nil; askPassword = false
    } catch {
      self.error = error.localizedDescription
      // Mauvais mot de passe : la transaction préparée reste valable, on peut réessayer.
      // Touch ID invalidé (empreintes modifiées) : on bascule sur le mot de passe.
      if (error as? CoreError)?.code == "bad_password" || error is Biometrics.Failure {
        askPassword = true
      } else {
        prepared = nil
      }
    }
  }
}

// MARK: Minage

struct MiningView: View {
  @EnvironmentObject var model: AppModel

  var body: some View {
    VStack(spacing: 18) {
      GlowCard {
        HStack(alignment: .center, spacing: 24) {
          VStack(alignment: .leading, spacing: 6) {
            Text(statusLine).font(.system(size: 14)).foregroundStyle(Theme.secondary)
            AmountText(amount: model.miner.running ? String(Int(model.miner.hashrate10)) : "0", unit: "H/s", size: 54)
          }
          Spacer()
          if model.miner.running {
            stat(t("Moyenne 60 s", "60 s average"), "\(Int(model.miner.hashrate60)) H/s")
            stat("Threads", "\(model.miner.threads)")
            stat(t("Parts", "Shares"), "\(model.miner.accepted)")
            stat(t("Refusées", "Rejected"), "\(model.miner.rejected)")
          }
          Button(model.miner.running ? t("Arrêter", "Stop") : t("Démarrer le minage", "Start mining")) {
            Task { model.miner.running ? await model.stopMiner() : await model.startMiner() }
          }
          .buttonStyle(PillButtonStyle(primary: !model.miner.running, compact: true))
        }
        .padding(6)
      }
      ErrorText(text: model.minerError)

      if model.usesP2Pool && model.p2pool.running {
        P2PoolCard()
      }

      HStack(alignment: .top, spacing: 18) {
        Card {
          VStack(alignment: .leading, spacing: 14) {
            Text(t("Puissance", "Power")).font(.system(size: 15, weight: .medium))
            Segments(
              selection: $model.profile,
              options: [("eco", t("Éco", "Eco")), ("balanced", t("Équilibré", "Balanced")), ("max", "Maximum"), ("auto", "Auto")])
            Text(profileHelp).caption()
            if model.profile == "auto" {
              HStack(spacing: 10) {
                Text(t("Inactif :", "When idle:")).font(.system(size: 13)).foregroundStyle(Theme.secondary)
                Segments(selection: $model.boostProfile, options: [("balanced", t("Équilibré", "Balanced")), ("max", "Maximum")])
              }
            }
            Divider().overlay(Color.white.opacity(0.08))
            Toggle(isOn: $model.pauseOnBattery) {
              Text(t("Suspendre sur batterie", "Pause on battery")).font(.system(size: 14))
            }
            .toggleStyle(.switch).tint(Theme.good)
            Text(t("Le minage se suspend aussi de lui-même si le Mac surchauffe.", "Mining also pauses by itself if the Mac overheats.")).caption()
          }
        }
        Card {
          VStack(alignment: .leading, spacing: 12) {
            Text("Pool").font(.system(size: 15, weight: .medium))
            TextField(t("hôte:port", "host:port"), text: $model.pool).field().disabled(model.miner.running)
            Text(t("Par défaut : P2Pool intégré (127.0.0.1:3333), lancé avec le minage sur la sidechain nano, faite pour les petits hashrates. Pool décentralisé, sans frais ni tiers de confiance : les gains arrivent directement à l'adresse principale du portefeuille, qui est publique sur la sidechain. P2Pool passe lui aussi par Tor : ni ses pairs ni les nœuds Monero ne voient votre adresse IP. Un pool distant est joint via Tor et doit être en .onion ou tls://.", "Default: built-in P2Pool (127.0.0.1:3333), started with mining on the nano sidechain, made for small hashrates. Decentralized, no fees, no trusted third party: rewards go straight to the wallet's main address, which is public on the sidechain. P2Pool goes through Tor too: neither its peers nor the Monero nodes see your IP address. A remote pool is reached through Tor and must be .onion or tls://."))
              .caption()
            Text(t("\(model.cores.p) cœurs performants · \(model.cores.e) efficaces · \(model.cpuInfo)", "\(model.cores.p) performance cores · \(model.cores.e) efficiency · \(model.cpuInfo)"))
              .font(.system(size: 12)).foregroundStyle(Theme.tertiary)
          }
        }
      }
    }
  }

  private var statusLine: String { model.minerStatusText }

  private var profileHelp: String {
    switch model.profile {
    case "eco": t("\(model.cores.e) cœurs efficaces en tâche de fond. Silencieux, le Mac reste fluide. Environ 600 H/s sur un M5.", "\(model.cores.e) efficiency cores in the background. Quiet, the Mac stays smooth. About 600 H/s on an M5.")
    case "max": t("Les \(model.cores.p + model.cores.e) cœurs à fond : environ 4 100 H/s sur un M5, avec de la chauffe.", "All \(model.cores.p + model.cores.e) cores flat out: about 4,100 H/s on an M5, with some heat.")
    case "auto":
      (model.autoBoosting
        ? t("En boost : le Mac est inactif depuis 3 min et branché. ", "Boosting: the Mac has been idle for 3 min and is plugged in. ")
        : t("En Éco pour l'instant. ", "Eco for now. "))
        + t("Éco tant que vous utilisez le Mac ; après 3 min sans clavier ni souris, sur secteur et sans surchauffe, passe au niveau choisi, puis revient en Éco dès que vous touchez le Mac.", "Eco while you use the Mac; after 3 min without keyboard or mouse, plugged in and not too hot, it steps up to the chosen level, and drops back to Eco as soon as you touch the Mac.")
    default: t("\(model.cores.p) cœurs performants : le meilleur compromis, environ 2 400 H/s sur un M5.", "\(model.cores.p) performance cores: the best trade-off, about 2,400 H/s on an M5.")
    }
  }

  private func stat(_ label: String, _ value: String) -> some View {
    VStack(alignment: .leading, spacing: 4) {
      Text(label).font(.system(size: 12)).foregroundStyle(Theme.secondary)
      Text(value).font(.system(size: 16, weight: .medium)).monospacedDigit()
    }
  }
}

/// P2Pool intégré : état de la sidechain et part du prochain bloc.
struct P2PoolCard: View {
  @EnvironmentObject var model: AppModel

  var body: some View {
    let p = model.p2pool
    Card {
      VStack(alignment: .leading, spacing: 14) {
        HStack(spacing: 10) {
          Image(systemName: p.status == "ready" ? "point.3.connected.trianglepath.dotted" : "arrow.triangle.2.circlepath")
            .foregroundStyle(p.status == "ready" ? Theme.good : Theme.secondary)
          Text("P2Pool nano").font(.system(size: 15, weight: .medium))
          Text(statusText).font(.system(size: 13)).foregroundStyle(Theme.secondary)
          Spacer()
        }
        HStack(alignment: .top, spacing: 28) {
          stat(t("Parts trouvées", "Shares found"), "\(p.sharesFound)")
          stat(t("Part du prochain bloc", "Share of next block"), String(format: "%.3f %%", locale: L10n.locale, p.rewardSharePercent))
          stat(t("Effort en cours", "Current effort"), String(format: "%.0f %%", locale: L10n.locale, p.currentEffort))
          stat(t("Pairs", "Peers"), "\(p.peers)")
          stat(t("Sidechain", "Sidechain"), p.poolHashrate > 0 ? "\(hashrate(p.poolHashrate)) · \(p.poolMiners) \(t("mineurs", "miners"))" : "—")
        }
        Text(t(
          "Une part est trouvée en moyenne toutes les quelques heures à ~4 kH/s ; elle compte environ 18 h. Les gains arrivent dans le portefeuille quand la sidechain trouve un bloc Monero, puis se débloquent après 60 confirmations.",
          "A share is found every few hours on average at ~4 kH/s; it counts for about 18 h. Rewards reach the wallet when the sidechain finds a Monero block, and unlock after 60 confirmations."))
          .caption()
      }
    }
  }

  private var statusText: String {
    switch model.p2pool.status {
    case "ready": t("connecté à la sidechain", "connected to the sidechain")
    case "exited": model.p2pool.message
    default: t("synchronisation…", "syncing…")
    }
  }

  private func hashrate(_ h: Double) -> String {
    h >= 1e6 ? String(format: "%.1f MH/s", locale: L10n.locale, h / 1e6) : String(format: "%.0f kH/s", locale: L10n.locale, h / 1e3)
  }

  private func stat(_ label: String, _ value: String) -> some View {
    VStack(alignment: .leading, spacing: 4) {
      Text(label).font(.system(size: 12)).foregroundStyle(Theme.secondary)
      Text(value).font(.system(size: 16, weight: .medium)).monospacedDigit()
    }
  }
}

// MARK: Réglages

struct SettingsView: View {
  @EnvironmentObject var model: AppModel
  @State private var node = ""
  @State private var nodeError: String?
  @State private var nodeBusy = false
  @State private var password = ""
  @State private var words: [String] = []
  @State private var seedError: String?

  var body: some View {
    HStack(alignment: .top, spacing: 18) {
      VStack(spacing: 18) {
        Card {
          VStack(alignment: .leading, spacing: 12) {
            Text(t("Nœud Monero", "Monero node")).font(.system(size: 15, weight: .medium))
            Text(model.nodeURL).font(.system(size: 12, design: .monospaced)).foregroundStyle(Theme.secondary).textSelection(.enabled)
            HStack(spacing: 10) {
              TextField(t("http://….onion:18081 ou https://…", "http://….onion:18081 or https://…"), text: $node).field()
              Button(nodeBusy ? "…" : t("Utiliser", "Use")) { Task { await useNode() } }.buttonStyle(.pillSmall).disabled(nodeBusy)
            }
            ErrorText(text: nodeError)
            Text(t("Le nœud ne voit jamais vos clés ni vos montants, et Tor lui cache votre adresse IP. Champ vide : nœuds publics par défaut. Les connexions en clair hors .onion sont refusées.", "The node never sees your keys or amounts, and Tor hides your IP address from it. Empty field: default public nodes. Cleartext connections outside .onion are refused."))
              .caption()
            Divider().overlay(Color.white.opacity(0.08))
            Toggle(isOn: $model.fastSync) {
              Text(t("Synchronisation rapide (sans Tor)", "Fast sync (without Tor)")).font(.system(size: 14))
            }
            .toggleStyle(.switch).tint(Theme.good)
            Text(t("Les blocs sont téléchargés en HTTPS direct, environ deux fois plus vite qu'à travers Tor. Les nœuds voient alors votre adresse IP et l'ancienneté de votre portefeuille, mais jamais vos adresses ni vos montants : les blocs entiers sont scannés sur ce Mac. Envois, frais et mises à jour passent toujours par Tor. Sans effet avec un nœud .onion.", "Blocks are downloaded over direct HTTPS, about twice as fast as through Tor. The nodes then see your IP address and how old your wallet is, but never your addresses or amounts: whole blocks are scanned on this Mac. Payments, fees and updates always go through Tor. No effect with a .onion node."))
              .caption()
            Text(t("Un nœud public ne peut pas dépenser vos fonds, mais il peut mentir : afficher un paiement reçu qui n'existe pas, ou affaiblir l'anonymat de vos envois. Pour des montants importants, utilisez votre propre nœud.", "A public node cannot spend your funds, but it can lie: show an incoming payment that does not exist, or weaken the anonymity of what you send. For large amounts, use your own node."))
              .caption()
          }
        }
        Card {
          VStack(alignment: .leading, spacing: 12) {
            Text(t("Réseau", "Network")).font(.system(size: 15, weight: .medium))
            Segments(
              selection: Binding(get: { model.net }, set: { new in Task { await model.switchNet(new) } }),
              options: [("mainnet", "Mainnet"), ("stagenet", t("Stagenet (essai)", "Stagenet (test)"))])
            Text(t(
              "Chaque réseau a son propre portefeuille. Changer de réseau verrouille le portefeuille et arrête le minage. Les XMR de stagenet n'ont aucune valeur : c'est un réseau d'essai.",
              "Each network has its own wallet. Switching locks the wallet and stops mining. Stagenet XMR have no value: it is a test network."))
              .caption()
          }
        }
        Card {
          VStack(alignment: .leading, spacing: 12) {
            Text(t("Langue", "Language")).font(.system(size: 15, weight: .medium))
            Segments(
              selection: $model.language,
              options: [("system", t("Système", "System")), ("fr", "Français"), ("en", "English")])
          }
        }
        Card {
          VStack(alignment: .leading, spacing: 12) {
            Toggle(isOn: $model.touchIDWanted) {
              Label(t("Déverrouiller avec Touch ID", "Unlock with Touch ID"), systemImage: "touchid")
                .font(.system(size: 15, weight: .medium))
            }
            .toggleStyle(.switch).tint(Theme.good)
            .disabled(!model.touchIDAvailable)
            Text(touchIDHelp).caption()
          }
        }
        Card {
          VStack(alignment: .leading, spacing: 12) {
            Text(t("Verrouillage automatique", "Auto-lock")).font(.system(size: 15, weight: .medium))
            Segments(selection: $model.autoLockMinutes, options: [(1, "1 min"), (5, "5 min"), (15, "15 min"), (30, "30 min")])
            Text(t("Le portefeuille se verrouille aussi dès que l'écran se met en veille ou que la session est verrouillée. Les clés sont alors effacées de la mémoire.", "The wallet also locks as soon as the display sleeps or the session is locked. Keys are then wiped from memory."))
              .caption()
          }
        }
      }
      VStack(spacing: 18) {
      Card {
        VStack(alignment: .leading, spacing: 12) {
          Text(t("Phrase secrète", "Secret phrase")).font(.system(size: 15, weight: .medium))
          if words.isEmpty {
            SecureField(t("Mot de passe", "Password"), text: $password).field().onSubmit { Task { await reveal() } }
            ErrorText(text: seedError)
            Button(t("Afficher les 25 mots", "Show the 25 words")) { Task { await reveal() } }.buttonStyle(.pillSmall).disabled(password.isEmpty)
          } else {
            MnemonicGrid(words: words)
            Button(t("Masquer", "Hide")) { words = [] }.buttonStyle(.pillSmall)
          }
          Text(t("À n'afficher que dans un lieu privé. La fenêtre est exclue des captures d'écran tant que les mots sont visibles.", "Only show it somewhere private. The window is excluded from screenshots while the words are visible."))
            .caption()
        }
      }
      RescanCard()
      UpdatesCard()
      }
    }
    .onAppear { node = model.customNode }
    .onDisappear { words = [] }
  }

  private var touchIDHelp: String {
    if !model.touchIDAvailable {
      return t(
        "Touch ID n'est pas disponible sur ce Mac (pas de capteur ou aucune empreinte enregistrée).",
        "Touch ID is not available on this Mac (no sensor or no fingerprint enrolled).")
    }
    if model.touchIDWanted && !model.touchIDReady {
      return t(
        "S'activera au prochain déverrouillage par mot de passe.",
        "Will turn on the next time you unlock with your password.")
    }
    return t(
      "Le mot de passe est chiffré par une clé du Secure Enclave que seule votre empreinte débloque. Ajouter ou retirer une empreinte désactive Touch ID jusqu'au prochain mot de passe. Ne posez le doigt que sur une demande que vous avez vous-même déclenchée dans MetalXMR : un autre programme peut afficher la même.",
      "Your password is encrypted with a Secure Enclave key that only your fingerprint unlocks. Adding or removing a fingerprint turns Touch ID off until you next enter your password. Only touch the sensor for a request you triggered yourself in MetalXMR: another program can show the same one.")
  }

  private func useNode() async {
    nodeBusy = true
    defer { nodeBusy = false }
    let previous = model.customNode
    model.customNode = node.trimmingCharacters(in: .whitespacesAndNewlines)
    do {
      try await model.connectNode()
      nodeError = nil
    } catch {
      nodeError = error.localizedDescription
      model.customNode = previous
    }
  }

  private func reveal() async {
    guard !password.isEmpty else { return }
    do {
      words = try await model.revealMnemonic(password: password).split(separator: " ").map(String.init)
      seedError = nil
    } catch { seedError = error.localizedDescription }
    password = ""
  }
}


// MARK: Rescan

/// Rescanner la chaîne : remet d'aplomb un solde ou un historique appris d'un nœud qui a menti.
struct RescanCard: View {
  @EnvironmentObject var model: AppModel
  @State private var password = ""
  @State private var height = ""
  @State private var busy = false
  @State private var error: String?
  @State private var done = false

  /// Champ vide : depuis la hauteur de restauration. Sinon un nombre entier positif.
  private var from: Int?? {
    let text = height.trimmingCharacters(in: .whitespaces)
    if text.isEmpty { return .some(nil) }
    guard let n = Int(text), n >= 0 else { return nil }
    return .some(n)
  }

  var body: some View {
    Card {
      VStack(alignment: .leading, spacing: 12) {
        Text(t("Rescanner la chaîne", "Rescan the chain")).font(.system(size: 15, weight: .medium))
        TextField(
          t("Depuis le bloc (vide : \(grouped(model.wallet.restoreHeight)))", "From block (empty: \(grouped(model.wallet.restoreHeight)))"),
          text: $height
        ).field()
        SecureField(t("Mot de passe", "Password"), text: $password).field().onSubmit { Task { await rescan() } }
        ErrorText(text: error)
        Button(busy ? "…" : (done ? t("Rescan lancé", "Rescan started") : t("Rescanner", "Rescan"))) { Task { await rescan() } }
          .buttonStyle(.pillSmall).disabled(busy || password.isEmpty || from == nil)
        Text(t(
          "Efface le solde et l'historique lus sur la chaîne, puis les relit depuis ce bloc. À utiliser si un nœud a affiché des paiements faux ou en a caché, de préférence après avoir changé de nœud. Vos clés et vos adresses ne changent pas.",
          "Erases the balance and history read from the chain, then reads them again from that block. Use it if a node showed payments that do not exist or hid some, ideally after switching nodes. Your keys and addresses do not change."))
          .caption()
      }
    }
  }

  private func rescan() async {
    guard !busy, !password.isEmpty, let from else { return }
    busy = true
    defer { busy = false }
    do {
      try await model.rescan(password: password, from: from)
      error = nil
      done = true
      height = ""
    } catch { self.error = error.localizedDescription }
    password = ""
  }
}

// MARK: Mises à jour

struct UpdatesCard: View {
  @EnvironmentObject var model: AppModel
  @EnvironmentObject var updater: Updater

  var body: some View {
    Card {
      VStack(alignment: .leading, spacing: 12) {
        HStack {
          Text(t("Mises à jour", "Updates")).font(.system(size: 15, weight: .medium))
          Spacer()
          Text("v\(updater.currentVersion) (\(updater.currentBuild))").font(.system(size: 12).monospacedDigit())
            .foregroundStyle(Theme.tertiary)
        }
        HStack(spacing: 10) {
          statusIcon
          VStack(alignment: .leading, spacing: 2) {
            Text(title).font(.system(size: 14, weight: .medium))
            if let detail { Text(detail).caption() }
          }
        }
        if case .downloading(_, let fraction) = updater.state {
          ProgressView(value: fraction).tint(.white)
        }
        if let release = updater.state.release, !release.notes.isEmpty {
          VStack(alignment: .leading, spacing: 6) {
            Text(t("Nouveautés de \(release.tag)", "What's new in \(release.tag)"))
              .font(.system(size: 13, weight: .medium))
            Text(Self.notes(release.notes))
              .font(.system(size: 13)).foregroundStyle(Theme.secondary)
              .fixedSize(horizontal: false, vertical: true)
              .textSelection(.enabled)
          }
          .padding(12)
          .background(Color.white.opacity(0.04), in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        }
        HStack(spacing: 10) {
          if case .ready = updater.state {
            Button(t("Redémarrer et installer", "Restart and install")) { Task { await model.installUpdate() } }
              .buttonStyle(.pillSmallPrimary)
          } else {
            Button(t("Rechercher", "Check now")) { updater.check() }
              .buttonStyle(.pillSmall)
              .disabled(updater.state.isBusy || !model.torReady)
          }
          if let release = updater.state.release {
            Button(t("Voir la release", "View release")) { NSWorkspace.shared.open(release.pageURL) }
              .buttonStyle(.pillSmall)
          }
          Spacer()
        }
        Segments(
          selection: $updater.channel, options: [(.stable, t("Stable", "Stable")), (.beta, t("Bêta", "Beta"))],
          disabled: updater.state.isBusy)
        Text(t(
          "Vérifiées au lancement, via Tor. Chaque mise à jour est contrôlée (SHA-256 et signature du développeur) avant d'être installée ; la version précédente est gardée en secours.",
          "Checked at launch, through Tor. Every update is verified (SHA-256 and developer signature) before it is installed; the previous version is kept as a backup."))
          .caption()
      }
    }
  }

  /// Notes de version en Markdown, sans liens cliquables : elles viennent de GitHub et ne sont pas
  /// couvertes par la signature, un compte compromis pourrait y glisser un lien piégé.
  static func notes(_ raw: String) -> AttributedString {
    guard var text = try? AttributedString(
      markdown: raw, options: .init(interpretedSyntax: .inlineOnlyPreservingWhitespace))
    else { return AttributedString(raw) }
    for run in text.runs where run.link != nil { text[run.range].link = nil }
    return text
  }

  @ViewBuilder private var statusIcon: some View {
    switch updater.state {
    case .checking, .downloading, .verifying, .installing: ProgressView().controlSize(.small)
    case .ready: Image(systemName: "arrow.down.circle.fill").foregroundStyle(Theme.good)
    case .failed: Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(Theme.warn)
    default: Image(systemName: "checkmark.circle").foregroundStyle(Theme.secondary)
    }
  }

  private var title: String {
    switch updater.state {
    case .idle: return t("Pas encore vérifié", "Not checked yet")
    case .checking: return t("Recherche…", "Checking…")
    case .upToDate: return t("MetalXMR est à jour", "MetalXMR is up to date")
    case .downloading(let r, _): return t("Téléchargement de la \(r.version)…", "Downloading \(r.version)…")
    case .verifying(let r): return t("Vérification de la \(r.version)…", "Verifying \(r.version)…")
    case .ready(let r, _): return t("Version \(r.version) prête", "Version \(r.version) ready")
    case .installing: return t("Installation…", "Installing…")
    case .failed: return t("Échec de la mise à jour", "Update failed")
    }
  }

  private var detail: String? {
    switch updater.state {
    case .upToDate(let date):
      return t("Vérifié à \(date.formatted(date: .omitted, time: .shortened))", "Checked at \(date.formatted(date: .omitted, time: .shortened))")
    case .downloading(_, let f): return "\(Int(f * 100)) %"
    case .verifying: return t("Contrôle du SHA-256 et de la signature", "Checking SHA-256 and signature")
    case .ready: return t("Le portefeuille sera verrouillé pendant l'installation.", "The wallet will be locked during installation.")
    case .failed(let message): return message
    default: return nil
    }
  }
}
