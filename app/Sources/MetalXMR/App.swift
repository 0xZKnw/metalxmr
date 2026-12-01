import SwiftUI

@main
struct MetalXMRApp: App {
  @StateObject private var model = AppModel()
  @AppStorage("menuBar") private var menuBar = true

  var body: some Scene {
    WindowGroup(Brand.name, id: "main") {
      RootView()
        .environmentObject(model)
        .environmentObject(model.updater)
        .frame(minWidth: 940, minHeight: 620)
        .preferredColorScheme(.dark)
        .tint(.white)
        .task { await model.startOnce() }
    }
    .windowStyle(.hiddenTitleBar)
    .defaultSize(width: 1160, height: 760)
    .commands {
      CommandGroup(after: .appInfo) {
        Button(t("Verrouiller", "Lock")) { Task { await model.lock() } }
          .keyboardShortcut("l", modifiers: .command)
          .disabled(model.phase != .ready)
      }
      CommandGroup(replacing: .newItem) {}
    }

    // Barre de menus : hashrate, solde (déverrouillé), minage et verrouillage sans ouvrir la fenêtre.
    MenuBarExtra(isInserted: $menuBar) {
      MenuBarView().environmentObject(model)
    } label: {
      Image(systemName: model.miner.running && !model.miner.paused ? "cpu.fill" : "cpu")
      if model.miner.running { Text("\(Int(model.miner.hashrate10)) H/s") }
    }
  }
}

struct RootView: View {
  @EnvironmentObject var model: AppModel

  var body: some View {
    ZStack {
      GlowBackground()
      switch model.phase {
      case .starting(let message):
        VStack(spacing: 22) {
          Logo(size: 44)
          ProgressView().controlSize(.small)
          Text(message).font(.system(size: 15)).foregroundStyle(Theme.secondary)
        }
      case .failed(let message):
        VStack(spacing: 16) {
          Image(systemName: "exclamationmark.triangle.fill").font(.system(size: 34)).foregroundStyle(Theme.warn)
          Text(t("Connexion impossible", "Cannot connect")).font(.system(size: 24, weight: .semibold))
          Text(message).font(.system(size: 15)).foregroundStyle(Theme.secondary).multilineTextAlignment(.center)
          Button(t("Réessayer", "Try again")) { Task { await model.start() } }.buttonStyle(.pill).padding(.top, 8)
          Button(t("Continuer hors ligne", "Continue offline")) { Task { await model.startOffline() } }.buttonStyle(.pillSecondary)
          Text(t("Hors ligne : pas de solde ni d'envoi, mais vous pouvez créer un portefeuille et signer des transactions préparées sur une autre machine.", "Offline: no balance and no sending, but you can create a wallet and sign transactions prepared on another machine."))
            .caption().multilineTextAlignment(.center)
        }
        .frame(maxWidth: 360)
        .padding(30)
      case .onboarding: OnboardingView()
      case .locked: UnlockView()
      case .ready: MainView()
      }
    }
    .overlay(alignment: .bottom) {
      // Hors de l'écran principal (qui a sa carte Mises à jour), l'état reste visible ici.
      if model.phase != .ready { UpdateFooter().padding(.bottom, 22) }
    }
    .foregroundStyle(.white)
  }
}

/// Nom affiché de l'application (un seul endroit à changer).
enum Brand {
  static let name = "MetalXMR"
}

enum Screen: String, CaseIterable, Identifiable {
  case home, receive, send, contacts, mining, offline, settings
  var id: String { rawValue }
  var title: String {
    switch self {
    case .home: t("Aperçu", "Overview")
    case .receive: t("Recevoir", "Receive")
    case .send: t("Envoyer", "Send")
    case .contacts: t("Carnet", "Contacts")
    case .offline: t("Hors ligne", "Offline")
    case .mining: t("Minage", "Mining")
    case .settings: t("Réglages", "Settings")
    }
  }
  var icon: String {
    switch self {
    case .home: "square.grid.2x2"
    case .receive: "arrow.down"
    case .send: "arrow.up"
    case .contacts: "person.2"
    case .offline: "lock.shield"
    case .mining: "cpu"
    case .settings: "gearshape"
    }
  }
  var shortcut: KeyEquivalent {
    switch self {
    case .home: "1"
    case .receive: "2"
    case .send: "3"
    case .contacts: "4"
    case .mining: "5"
    case .offline: "6"
    case .settings: "7"
    }
  }
}

/// Fenêtre principale : barre latérale + contenu.
struct MainView: View {
  @EnvironmentObject var model: AppModel
  #if DEMO
    /// Aperçu : l'écran de départ se choisit par une variable d'environnement.
    @State private var screen = Screen(rawValue: ProcessInfo.processInfo.environment["METALXMR_DEMO_SCREEN"] ?? "") ?? .home
  #else
    @State private var screen: Screen = .home
  #endif

  var body: some View {
    HStack(spacing: 0) {
      Sidebar(screen: $screen)
      ScrollView {
        VStack(alignment: .leading, spacing: 20) {
          Text(screen.title).font(.system(size: 26, weight: .semibold)).padding(.top, 30)
          switch screen {
          case .home: HomeView(screen: $screen)
          case .receive: ReceiveView()
          case .send: SendView()
          case .contacts: ContactsView()
          case .offline: OfflineView()
          case .mining: MiningView()
          case .settings: SettingsView()
          }
        }
        .padding(.horizontal, 30)
        .padding(.bottom, 30)
        .frame(maxWidth: 1080, alignment: .leading)
        .frame(maxWidth: .infinity, alignment: .leading)
      }
      .scrollIndicators(.never)
      .id(model.french)
    }
  }
}

struct Sidebar: View {
  @EnvironmentObject var model: AppModel
  @EnvironmentObject var updater: Updater
  @Binding var screen: Screen

  var body: some View {
    VStack(alignment: .leading, spacing: 4) {
      HStack(spacing: 10) {
        Logo(size: 20)
        Text(Brand.name).font(.system(size: 17, weight: .semibold))
      }
      .padding(.horizontal, 12).padding(.top, 44).padding(.bottom, 22)

      ForEach(Screen.allCases) { item in
        Button { screen = item } label: {
          HStack(spacing: 12) {
            Image(systemName: item.icon).font(.system(size: 14, weight: .medium)).frame(width: 20)
            Text(item.title).font(.system(size: 14, weight: .medium))
            Spacer()
            if item == .mining, model.miner.running {
              Circle().fill(Theme.good).frame(width: 7, height: 7)
            }
          }
          .padding(.vertical, 9).padding(.horizontal, 12)
          .foregroundStyle(screen == item ? Color.white : Theme.secondary)
          .background(screen == item ? Color.white.opacity(0.10) : .clear, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
          .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .keyboardShortcut(item.shortcut, modifiers: .command)
        .help("\(item.title) (⌘\(String(item.shortcut.character)))")
      }

      Spacer()

      if updater.hasUpdate {
        Button { screen = .settings } label: {
          HStack(spacing: 10) {
            Image(systemName: "arrow.down.circle.fill").foregroundStyle(Theme.good)
            VStack(alignment: .leading, spacing: 1) {
              Text(t("Mise à jour", "Update")).font(.system(size: 13, weight: .medium))
              Text(updateDetail).font(.system(size: 11)).foregroundStyle(Theme.secondary)
            }
            Spacer(minLength: 0)
          }
          .padding(10)
          .background(Theme.good.opacity(0.12), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
          .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .padding(.bottom, 10)
      }

      VStack(alignment: .leading, spacing: 9) {
        if model.offline {
          statusLine(icon: "wifi.slash", text: t("Hors ligne", "Offline"), tint: Theme.warn)
            .help(t("Ni Tor ni nœud : le solde n'est pas mis à jour", "No Tor, no node: the balance is not updated"))
        } else {
          statusLine(icon: "shield.lefthalf.filled", text: t("Tor actif", "Tor active"), tint: Theme.good)
        }
        if model.wallet.viewOnly {
          statusLine(icon: "eye", text: t("Lecture seule", "View-only"), tint: Theme.secondary)
        }
        if !model.walletName.isEmpty {
          statusLine(icon: "wallet.bifold", text: model.walletName, tint: Theme.secondary)
        }
        if model.offline {
        } else if let error = model.syncError {
          statusLine(icon: "exclamationmark.triangle.fill", text: t("Nœud injoignable", "Node unreachable"), tint: Theme.warn).help(error)
        } else if model.syncRemaining > 2 {
          statusLine(icon: "arrow.triangle.2.circlepath", text: syncStatus, tint: Theme.secondary)
            .help(t("Bloc \(grouped(model.wallet.scannedHeight)) sur \(grouped(model.nodeHeight))", "Block \(grouped(model.wallet.scannedHeight)) of \(grouped(model.nodeHeight))"))
        } else {
          statusLine(icon: "checkmark.circle", text: t("Bloc \(model.nodeHeight)", "Block \(model.nodeHeight)"), tint: Theme.secondary)
        }
        if model.net != "mainnet" {
          statusLine(icon: "flask", text: t("Stagenet (essai)", "Stagenet (test)"), tint: Theme.warn)
            .help(t("Réseau d'essai : ces XMR n'ont aucune valeur", "Test network: these XMR have no value"))
        }
      }
      .padding(.horizontal, 12).padding(.bottom, 12)

      Button { Task { await model.lock() } } label: {
        Label(t("Verrouiller", "Lock"), systemImage: "lock").frame(maxWidth: .infinity)
      }
      .buttonStyle(PillButtonStyle(primary: false, compact: true, stretch: true))
      .help(t("Verrouiller (⌘L)", "Lock (⌘L)"))
    }
    .padding(12)
    .frame(width: 216)
    .background(Color.black.opacity(0.28))
    .overlay(alignment: .trailing) { Rectangle().fill(Color.white.opacity(0.05)).frame(width: 1) }
  }

  private var syncStatus: String {
    let pct = t("\(Int(model.syncFraction * 100)) %", "\(Int(model.syncFraction * 100))%")
    guard let eta = model.syncETA else { return t("Sync \(pct)", "Sync \(pct)") }
    return t("Sync \(pct) · \(formatDuration(eta))", "Sync \(pct) · \(formatDuration(eta))")
  }

  private var updateDetail: String {
    switch updater.state {
    case .ready(let r, _): return t("\(r.version) prête à installer", "\(r.version) ready to install")
    case .downloading(let r, let f): return "\(r.version) · \(Int(f * 100)) %"
    default: return updater.state.release?.version ?? ""
    }
  }

  private func statusLine(icon: String, text: String, tint: Color) -> some View {
    HStack(spacing: 8) {
      Image(systemName: icon).font(.system(size: 11)).foregroundStyle(tint).frame(width: 16)
      Text(text).font(.system(size: 12)).foregroundStyle(Theme.secondary)
    }
  }
}

/// Pied de page des écrans d'accueil et de déverrouillage : version et mise à jour disponible.
struct UpdateFooter: View {
  @EnvironmentObject var model: AppModel
  @EnvironmentObject var updater: Updater

  var body: some View {
    switch updater.state {
    case .ready(let release, _):
      HStack(spacing: 12) {
        Image(systemName: "arrow.down.circle.fill").foregroundStyle(Theme.good)
        Text(t("MetalXMR \(release.version) est prête", "MetalXMR \(release.version) is ready")).font(.system(size: 13))
        Button(t("Redémarrer et installer", "Restart and install")) { Task { await model.installUpdate() } }
          .buttonStyle(.pillSmallPrimary)
      }
      .padding(.leading, 16).padding(.trailing, 6).padding(.vertical, 6)
      .background(Theme.card, in: Capsule())
      .overlay(Capsule().strokeBorder(Theme.cardStroke))
    case .downloading(let release, let fraction):
      Text(t("Téléchargement de la mise à jour \(release.version)… \(Int(fraction * 100)) %",
             "Downloading update \(release.version)… \(Int(fraction * 100)) %"))
        .font(.system(size: 12)).foregroundStyle(Theme.secondary)
    case .installing:
      Text(t("Installation de la mise à jour…", "Installing the update…")).font(.system(size: 12)).foregroundStyle(Theme.secondary)
    case .failed(let message):
      Text(t("Mise à jour impossible : \(message)", "Update failed: \(message)"))
        .font(.system(size: 12)).foregroundStyle(Theme.warn).multilineTextAlignment(.center)
        .fixedSize(horizontal: false, vertical: true)
    case .upToDate:
      Text(t("MetalXMR \(updater.currentVersion) · à jour", "MetalXMR \(updater.currentVersion) · up to date"))
        .font(.system(size: 12)).foregroundStyle(Theme.tertiary)
    default:
      Text("MetalXMR \(updater.currentVersion)").font(.system(size: 12)).foregroundStyle(Theme.tertiary)
    }
  }
}
