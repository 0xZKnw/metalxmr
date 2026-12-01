import SwiftUI

/// Aperçu : solde et activité à gauche, état et minage à droite.
struct HomeView: View {
  @EnvironmentObject var model: AppModel
  @Binding var screen: Screen

  var body: some View {
    HStack(alignment: .top, spacing: 18) {
      VStack(spacing: 18) {
        BalanceCard(screen: $screen)
        ActivityCard()
      }
      VStack(spacing: 18) {
        ConnectionCard(screen: $screen)
        MiningCard(screen: $screen)
      }
      .frame(width: 300)
    }
  }
}

struct BalanceCard: View {
  @EnvironmentObject var model: AppModel
  @Binding var screen: Screen

  var body: some View {
    GlowCard {
      VStack(alignment: .leading, spacing: 18) {
        VStack(alignment: .leading, spacing: 6) {
          Text(t("Solde total", "Total balance")).font(.system(size: 14)).foregroundStyle(Theme.secondary)
          AmountText(amount: model.wallet.balance, size: 54)
          if let fiat = model.fiatText(model.wallet.balance) {
            Text(fiat).font(.system(size: 15, weight: .medium)).foregroundStyle(Theme.secondary)
          }
          Text(detail).font(.system(size: 13)).foregroundStyle(Theme.tertiary)
        }
        HStack(spacing: 10) {
          Button { screen = .receive } label: { Label(t("Recevoir", "Receive"), systemImage: "arrow.down") }
            .buttonStyle(.pillSmallPrimary)
          Button { screen = .send } label: { Label(t("Envoyer", "Send"), systemImage: "arrow.up") }
            .buttonStyle(.pillSmall)
          Spacer()
        }
      }
      .padding(6)
    }
  }

  private var detail: String {
    if model.wallet.pendingOut != "0" { return t("Un envoi attend sa confirmation", "A payment is waiting for confirmation") }
    if model.wallet.unlocked != model.wallet.balance {
      return t("\(amt(model.wallet.unlocked)) XMR disponibles · le reste se débloque après 10 confirmations", "\(amt(model.wallet.unlocked)) XMR available · the rest unlocks after 10 confirmations")
    }
    return t("Entièrement disponible", "Fully available")
  }
}

struct ActivityCard: View {
  @EnvironmentObject var model: AppModel

  var body: some View {
    Card(padding: 8) {
      VStack(alignment: .leading, spacing: 0) {
        HStack {
          Text(t("Activité", "Activity")).font(.system(size: 15, weight: .medium))
          Spacer()
          if !model.history.isEmpty {
            Button(t("Exporter en CSV…", "Export as CSV…")) { _ = Files.save(model.historyCSV(), name: "metalxmr-history.csv") }
              .buttonStyle(.plain).font(.system(size: 12)).foregroundStyle(Theme.secondary)
              .help(t("Toutes les transactions, pour un tableur ou la comptabilité", "All transactions, for a spreadsheet or accounting"))
          }
        }
        .padding(.horizontal, 12).padding(.top, 10).padding(.bottom, 6)
        if model.history.isEmpty {
          VStack(spacing: 8) {
            Image(systemName: "tray").font(.system(size: 24)).foregroundStyle(Theme.tertiary)
            Text(t("Aucune transaction", "No transactions yet")).font(.system(size: 15, weight: .medium))
            Text(t("Partagez une adresse depuis « Recevoir » pour recevoir vos premiers XMR.", "Share an address from “Receive” to get your first XMR."))
              .font(.system(size: 13)).foregroundStyle(Theme.secondary)
          }
          .frame(maxWidth: .infinity)
          .padding(.vertical, 44)
        } else {
          ForEach(model.history) { tx in TxRow(tx: tx) }
        }
      }
    }
  }
}

struct TxRow: View {
  @EnvironmentObject var model: AppModel
  let tx: TxEntry
  @State private var expanded = false
  @State private var hovering = false
  @State private var note = ""
  @State private var proof: String?

  private var title: String {
    if tx.coinbase { return t("Minage", "Mining") }
    if tx.incoming { return tx.label.map { t("Reçu · \($0)", "Received · \($0)") } ?? t("Reçu", "Received") }
    return model.contactName(tx.dest).map { t("Envoyé à \($0)", "Sent to \($0)") } ?? t("Envoyé", "Sent")
  }

  var body: some View {
    VStack(alignment: .leading, spacing: 12) {
      HStack(spacing: 14) {
        Image(systemName: tx.coinbase ? "cpu" : (tx.incoming ? "arrow.down" : "arrow.up"))
          .font(.system(size: 14, weight: .semibold))
          .frame(width: 36, height: 36)
          .background(tx.incoming ? Theme.good.opacity(0.9) : Theme.accent, in: Circle())
        VStack(alignment: .leading, spacing: 2) {
          Text(title).font(.system(size: 15, weight: .medium)).lineLimit(1)
          Text(tx.note.map { "\(subtitle) · \($0)" } ?? subtitle).font(.system(size: 12)).foregroundStyle(Theme.secondary).lineLimit(1)
        }
        Spacer(minLength: 8)
        Text("\(tx.incoming ? "+" : "−")\(amt(tx.amount)) XMR").font(.system(size: 15, weight: .medium)).monospacedDigit()
          .lineLimit(1).fixedSize()
        Image(systemName: "chevron.right").font(.system(size: 11, weight: .semibold)).foregroundStyle(Theme.tertiary)
          .rotationEffect(.degrees(expanded ? 90 : 0))
      }
      if expanded {
        VStack(alignment: .leading, spacing: 6) {
          detail("Transaction", tx.id)
          if tx.dests.count > 1 {
            ForEach(Array(tx.dests.enumerated()), id: \.offset) { _, d in
              detail(t("Destinataire", "Recipient"), "\(amt(d.amount)) XMR → \(d.dest)")
            }
          } else if let dest = tx.dest {
            detail(t("Destinataire", "Recipient"), dest)
          }
          if let fee = tx.fee { detail(t("Frais", "Fee"), "\(amt(fee)) XMR") }
          if let height = tx.height { detail(t("Bloc", "Block"), "\(height) · \(tx.confirmations) confirmations") }
          if let fiat = model.fiatText(tx.amount) { detail(t("Valeur", "Value"), t("\(fiat) au cours actuel", "\(fiat) at today's price")) }
          HStack(spacing: 8) {
            TextField(t("Note personnelle", "Personal note"), text: $note)
              .textFieldStyle(.plain).font(.system(size: 12))
              .padding(.horizontal, 10).padding(.vertical, 7)
              .background(Color.white.opacity(0.07), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
              .onSubmit { Task { await model.setNote(tx: tx.id, note: note) } }
            Button(t("Enregistrer", "Save")) { Task { await model.setNote(tx: tx.id, note: note) } }
              .buttonStyle(.plain).font(.system(size: 12)).disabled(note == (tx.note ?? ""))
            if tx.hasProof {
              Button(proof == nil ? t("Copier la preuve de paiement", "Copy payment proof") : t("Preuve copiée", "Proof copied")) {
                Task {
                  if let text = try? await model.txProof(tx.id) {
                    copyToClipboard(text)
                    proof = text
                  }
                }
              }
              .buttonStyle(.plain).font(.system(size: 12)).foregroundStyle(Theme.good)
              .help(t("Clé de transaction : elle prouve au destinataire que ce paiement vient de vous", "Transaction key: it proves to the recipient that this payment came from you"))
            }
          }
          .padding(.top, 4)
        }
        .padding(.leading, 50)
        .onAppear { note = tx.note ?? "" }
      }
    }
    .padding(.vertical, 10).padding(.horizontal, 12)
    .background(hovering ? Color.white.opacity(0.045) : .clear, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
    .contentShape(Rectangle())
    .onTapGesture { withAnimation(.easeOut(duration: 0.15)) { expanded.toggle() } }
    .onHover { hovering = $0 }
  }

  private var subtitle: String {
    guard tx.height != nil else { return t("En attente de minage", "Waiting to be mined") }
    let date = tx.time.map {
      $0.formatted(Date.FormatStyle(date: .abbreviated, time: .shortened).locale(L10n.locale))
    } ?? ""
    return tx.confirmations < 10 ? "\(tx.confirmations)/10 confirmations" : date
  }

  private func detail(_ label: String, _ value: String) -> some View {
    HStack(alignment: .top, spacing: 10) {
      Text(label).font(.system(size: 12)).foregroundStyle(Theme.tertiary).frame(width: 84, alignment: .leading)
      Text(value).font(.system(size: 12, design: .monospaced)).foregroundStyle(Theme.secondary).textSelection(.enabled)
        .fixedSize(horizontal: false, vertical: true)
    }
  }
}

/// État de la connexion et de la synchronisation.
struct ConnectionCard: View {
  @EnvironmentObject var model: AppModel
  @Binding var screen: Screen

  var body: some View {
    Card {
      VStack(alignment: .leading, spacing: 12) {
        if let error = model.syncError {
          header(icon: "exclamationmark.triangle.fill", tint: Theme.warn, title: t("Nœud injoignable", "Node unreachable"))
          Text(error).caption()
          Button(t("Changer de nœud", "Change node")) { screen = .settings }.buttonStyle(.pillSmall)
        } else if model.syncRemaining > 2 {
          HStack(alignment: .firstTextBaseline) {
            header(icon: "arrow.triangle.2.circlepath", tint: Theme.good, title: t("Synchronisation", "Syncing"))
            Spacer()
            Text(percent).font(.system(size: 15, weight: .medium, design: .monospaced)).foregroundStyle(Theme.secondary)
          }
          ProgressView(value: model.syncFraction).tint(.white)
          HStack {
            Text("\(grouped(model.wallet.scannedHeight)) / \(grouped(model.nodeHeight))")
              .lineLimit(1).minimumScaleFactor(0.8)
              .help(t("Bloc scanné / hauteur du nœud", "Scanned block / node height"))
            Spacer(minLength: 8)
            Text(etaText).lineLimit(1)
          }
          .font(.system(size: 12, design: .monospaced)).foregroundStyle(Theme.secondary)
          Text(detail).caption()
        } else {
          header(icon: "shield.lefthalf.filled", tint: Theme.good, title: t("Connexion protégée", "Protected connection"))
          if model.directSync {
            Text(t("Envois et mises à jour passent par Tor ; les blocs sont téléchargés en direct (synchronisation rapide). Le nœud ne voit ni vos clés, ni vos adresses, ni vos montants.", "Payments and updates go through Tor; blocks are downloaded directly (fast sync). The node never sees your keys, addresses or amounts.")).caption()
          } else {
            Text(t("Tout le trafic passe par Tor : le nœud ne voit ni votre adresse IP, ni vos clés, ni vos montants.", "All traffic goes through Tor: the node never sees your IP address, your keys or your amounts.")).caption()
          }
        }
      }
    }
  }

  private var percent: String {
    let n = String(format: "%.1f", locale: L10n.locale, model.syncFraction * 100)
    return t("\(n) %", "\(n)%")
  }

  private var etaText: String {
    guard let eta = model.syncETA else { return t("estimation…", "estimating…") }
    return t("reste \(formatDuration(eta))", "\(formatDuration(eta)) left")
  }

  private var detail: String {
    let remaining = grouped(model.syncRemaining)
    guard model.syncRate > 0 else {
      return t("\(remaining) blocs à scanner. Le solde s'actualise au fil du scan.", "\(remaining) blocks to scan. Your balance updates as the scan progresses.")
    }
    let speed = model.syncRate >= 10 ? String(Int(model.syncRate.rounded())) : String(format: "%.1f", locale: L10n.locale, model.syncRate)
    return t("\(remaining) blocs restants · \(speed) blocs/s. Le solde s'actualise au fil du scan.", "\(remaining) blocks left · \(speed) blocks/s. Your balance updates as the scan progresses.")
  }

  private func header(icon: String, tint: Color, title: String) -> some View {
    HStack(spacing: 10) {
      Image(systemName: icon).font(.system(size: 15)).foregroundStyle(tint)
      Text(title).font(.system(size: 15, weight: .medium))
    }
  }
}

/// Raccourci de minage sur l'aperçu.
struct MiningCard: View {
  @EnvironmentObject var model: AppModel
  @Binding var screen: Screen

  var body: some View {
    Card {
      VStack(alignment: .leading, spacing: 12) {
        HStack {
          Text(t("Minage", "Mining")).font(.system(size: 15, weight: .medium))
          Spacer()
          Button(t("Détails", "Details")) { screen = .mining }.buttonStyle(.plain).font(.system(size: 12)).foregroundStyle(Theme.secondary)
        }
        AmountText(amount: model.miner.running ? String(Int(model.miner.hashrate10)) : "0", unit: "H/s", size: 34)
        Text(model.miner.running ? "\(model.miner.threads) threads · \(model.minerStatusText)" : t("À l'arrêt", "Stopped")).caption()
        Button(model.miner.running ? t("Arrêter", "Stop") : t("Démarrer", "Start")) {
          Task { model.miner.running ? await model.stopMiner() : await model.startMiner() }
        }
        .buttonStyle(PillButtonStyle(primary: !model.miner.running, compact: true, stretch: true))
        ErrorText(text: model.minerError)
      }
    }
  }
}

/// Nombre avec séparateur de milliers dans la langue de l'interface.
func grouped(_ n: Int) -> String {
  n.formatted(.number.locale(L10n.locale))
}

/// Durée approximative et lisible : « < 1 min », « 12 min », « 3 h 05 », « 2 j 4 h ».
func formatDuration(_ seconds: TimeInterval) -> String {
  let minutes = Int((seconds / 60).rounded(.up))
  if minutes <= 1 { return t("< 1 min", "< 1 min") }
  if minutes < 60 { return "\(minutes) min" }
  let hours = minutes / 60
  if hours < 24 { return String(format: "%d h %02d", hours, minutes % 60) }
  return t("\(hours / 24) j \(hours % 24) h", "\(hours / 24) d \(hours % 24) h")
}
