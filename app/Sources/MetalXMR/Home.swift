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
        Text(t("Activité", "Activity")).font(.system(size: 15, weight: .medium)).padding(.horizontal, 12).padding(.top, 10).padding(.bottom, 6)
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
  let tx: TxEntry
  @State private var expanded = false
  @State private var hovering = false

  var body: some View {
    VStack(alignment: .leading, spacing: 12) {
      HStack(spacing: 14) {
        Image(systemName: tx.incoming ? "arrow.down" : "arrow.up")
          .font(.system(size: 14, weight: .semibold))
          .frame(width: 36, height: 36)
          .background(tx.incoming ? Theme.good.opacity(0.9) : Theme.accent, in: Circle())
        VStack(alignment: .leading, spacing: 2) {
          Text(tx.incoming ? t("Reçu", "Received") : t("Envoyé", "Sent")).font(.system(size: 15, weight: .medium))
          Text(subtitle).font(.system(size: 12)).foregroundStyle(Theme.secondary).lineLimit(1)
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
          if let dest = tx.dest { detail(t("Destinataire", "Recipient"), dest) }
          if let fee = tx.fee { detail(t("Frais", "Fee"), "\(amt(fee)) XMR") }
          if let height = tx.height { detail(t("Bloc", "Block"), "\(height) · \(tx.confirmations) confirmations") }
        }
        .padding(.leading, 50)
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
        } else if behind > 2 {
          header(icon: "arrow.triangle.2.circlepath", tint: Theme.good, title: t("Synchronisation", "Syncing"))
          ProgressView(value: progress).tint(.white)
          Text(t("Bloc \(model.wallet.scannedHeight) sur \(model.nodeHeight). Le solde s'actualise au fil du scan.", "Block \(model.wallet.scannedHeight) of \(model.nodeHeight). Your balance updates as the scan progresses.")).caption()
        } else {
          header(icon: "shield.lefthalf.filled", tint: Theme.good, title: t("Connexion protégée", "Protected connection"))
          Text(t("Tout le trafic passe par Tor : le nœud ne voit ni votre adresse IP, ni vos clés, ni vos montants.", "All traffic goes through Tor: the node never sees your IP address, your keys or your amounts.")).caption()
        }
      }
    }
  }

  private var behind: Int { model.nodeHeight - model.wallet.scannedHeight }

  private var progress: Double {
    let start = Double(model.syncStart)
    let total = Double(model.nodeHeight) - start
    guard total > 0 else { return 1 }
    return min(1, max(0, (Double(model.wallet.scannedHeight) - start) / total))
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
