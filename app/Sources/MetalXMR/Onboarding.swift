import SwiftUI

struct OnboardingView: View {
  @EnvironmentObject var model: AppModel
  enum Step { case choose, create, backup(String), restore, viewOnly, mainnetKeys }
  /// Wallets mainnet de ce Mac, dont les clés peuvent servir ici (réseaux d'essai seulement).
  @State private var mainnetWallets: [String] = []
  @State private var mainnetSource = ""
  @State private var step: Step = .choose
  @State private var password = ""
  @State private var confirm = ""
  @State private var mnemonic = ""
  @State private var height = ""
  @State private var saved = false
  @State private var busy = false
  @State private var error: String?

  var body: some View {
    ScrollView {
      VStack(spacing: 26) {
        VStack(spacing: 16) {
          Logo(size: 44)
          Text(Brand.name).font(.system(size: 40, weight: .semibold))
          Text(t("Votre portefeuille Monero, privé par défaut.", "Your Monero wallet, private by default.")).font(.system(size: 17)).foregroundStyle(Theme.secondary)
        }
        .padding(.top, 70)

        Segments(
          selection: Binding(get: { model.net }, set: { new in Task { await model.switchNet(new) } }),
          options: [("stagenet", t("Stagenet (essai)", "Stagenet (test)")), ("mainnet", "Mainnet")]
        )
        .frame(width: 320)
        if !model.walletName.isEmpty || model.walletNames.count > 1 {
          HStack(spacing: 10) {
            Text(t("Portefeuille : \(model.walletTitle(model.walletName))", "Wallet: \(model.walletTitle(model.walletName))"))
              .font(.system(size: 13)).foregroundStyle(Theme.secondary)
            // Retour à un wallet existant plutôt que d'en créer un nouveau.
            ForEach(model.walletNames.filter { $0 != model.walletName }, id: \.self) { other in
              Button(t("Ouvrir « \(model.walletTitle(other)) »", "Open “\(model.walletTitle(other))”")) { Task { await model.switchWallet(other) } }
                .buttonStyle(.plain).font(.system(size: 13))
            }
          }
        }
        if model.offline {
          Label(t("Hors ligne : la hauteur de départ est estimée d'après l'horloge de ce Mac.", "Offline: the starting height is estimated from this Mac's clock."), systemImage: "wifi.slash")
            .font(.system(size: 13)).foregroundStyle(Theme.warn)
        }

        switch step {
        case .choose: choose
        case .create: createForm
        case .backup(let words): backup(words)
        case .restore: restoreForm
        case .mainnetKeys: mainnetKeysForm
        case .viewOnly:
          Card {
            VStack(alignment: .leading, spacing: 14) {
              Text(t("Lecture seule", "View-only")).font(.system(size: 20, weight: .medium))
              Text(t("Suit un solde sans pouvoir dépenser.", "Follows a balance without being able to spend."))
                .caption()
              passwordFields
              ViewOnlyRestoreForm(password: $password, passwordValid: passwordValid) { password = ""; confirm = "" }
              Button(t("Retour", "Back")) { step = .choose; error = nil }.buttonStyle(.pillSecondary)
            }
          }
        }
      }
      .padding(.horizontal, 22).padding(.bottom, 30)
      .frame(maxWidth: 480)
      .frame(maxWidth: .infinity)
    }
    .scrollIndicators(.never)
    .task(id: model.net) {
      mainnetWallets = model.net == "mainnet" ? [] : await model.mainnetWallets()
      mainnetSource = mainnetWallets.first ?? ""
    }
  }

  private var mainnetKeysForm: some View {
    Card {
      VStack(alignment: .leading, spacing: 14) {
        Text(t("Mes clés du mainnet", "My mainnet keys")).font(.system(size: 20, weight: .medium))
        Text(t("La même phrase secrète, sur ce réseau d'essai : les adresses y sont différentes et les fonds du mainnet n'y apparaissent pas. Le coffre créé ici prend le même mot de passe.", "The same secret phrase, on this test network: addresses differ here and mainnet funds do not show. The vault created here takes the same password."))
          .caption()
        if mainnetWallets.count > 1 {
          Segments(selection: $mainnetSource, options: mainnetWallets.map { ($0, model.walletTitle($0)) })
        }
        SecureField(t("Mot de passe du portefeuille mainnet", "Password of the mainnet wallet"), text: $password).field()
          .onSubmit { Task { await useMainnetKeys() } }
        ErrorText(text: error)
        Button(busy ? t("Création…", "Creating…") : t("Utiliser ces clés", "Use these keys")) { Task { await useMainnetKeys() } }
          .buttonStyle(.pill).disabled(password.isEmpty || busy)
        Button(t("Retour", "Back")) { step = .choose; error = nil; password = "" }.buttonStyle(.pillSecondary)
      }
    }
  }

  private func useMainnetKeys() async {
    guard !busy, !password.isEmpty else { return }
    busy = true
    defer { busy = false }
    do {
      try await model.useMainnetKeys(source: mainnetSource, password: password)
      password = ""; error = nil
    } catch { self.error = error.localizedDescription }
  }

  private var choose: some View {
    VStack(spacing: 12) {
      if !mainnetWallets.isEmpty {
        Button(t("Utiliser mes clés du mainnet", "Use my mainnet keys")) { step = .mainnetKeys; password = ""; error = nil }.buttonStyle(.pill)
        Button(t("Créer un portefeuille", "Create a wallet")) { step = .create }.buttonStyle(.pillSecondary)
      } else {
        Button(t("Créer un portefeuille", "Create a wallet")) { step = .create }.buttonStyle(.pill)
      }
      Button(t("Restaurer depuis 25 mots", "Restore from 25 words")) { step = .restore }.buttonStyle(.pillSecondary)
      Button(t("Suivre en lecture seule", "Follow view-only")) { step = .viewOnly }.buttonStyle(.pillSecondary)
      Text(model.net == "mainnet"
        ? t("De vrais XMR : commencez petit.", "Real XMR: start small.")
        : t("Réseau d'essai, sans valeur.", "Test network, no value."))
        .caption().multilineTextAlignment(.center).padding(.top, 6)
    }
    .padding(.top, 20)
  }

  /// Même règle que le moteur : 10 caractères, dont au moins 5 différents.
  private var passwordValid: Bool { password.count >= 10 && Set(password).count >= 5 && password == confirm }

  @ViewBuilder private var passwordFields: some View {
    SecureField(t("Mot de passe (10 caractères minimum)", "Password (10 characters minimum)"), text: $password).field()
    SecureField(t("Confirmer le mot de passe", "Confirm password"), text: $confirm).field()
    Text(t("Irrécupérable : seule la phrase de 25 mots restaure vos fonds.", "It cannot be recovered: only the 25-word phrase restores your funds."))
      .caption()
    if model.touchIDAvailable {
      Toggle(isOn: $model.touchIDWanted) {
        Text(t("Déverrouiller avec Touch ID", "Unlock with Touch ID")).font(.system(size: 14))
      }
      .toggleStyle(.switch).tint(Theme.good)
    }
  }

  private var createForm: some View {
    Card {
      VStack(alignment: .leading, spacing: 14) {
        Text(t("Nouveau portefeuille", "New wallet")).font(.system(size: 20, weight: .medium))
        passwordFields
        ErrorText(text: error)
        Button(busy ? t("Création…", "Creating…") : t("Créer", "Create")) { Task { await create() } }.buttonStyle(.pill).disabled(!passwordValid || busy)
        Button(t("Retour", "Back")) { step = .choose; error = nil }.buttonStyle(.pillSecondary)
      }
    }
  }

  private func backup(_ words: String) -> some View {
    GlowCard {
      VStack(alignment: .leading, spacing: 16) {
        HStack(alignment: .top, spacing: 14) {
          Image(systemName: "exclamationmark.triangle.fill").font(.system(size: 19)).foregroundStyle(Theme.warn)
          VStack(alignment: .leading, spacing: 5) {
            Text(t("Notez votre phrase secrète", "Write down your secret phrase")).font(.system(size: 19, weight: .medium))
            Text(t("Ces 25 mots sont votre argent. Écrivez-les sur papier, dans l'ordre. Ne les photographiez pas : quiconque les lit peut tout dépenser.", "These 25 words are your money. Write them on paper, in order. Don't photograph them: anyone who reads them can spend everything."))
              .caption()
          }
        }
        MnemonicGrid(words: words.split(separator: " ").map(String.init))
        Toggle(isOn: $saved) { Text(t("J'ai noté les 25 mots sur papier", "I wrote the 25 words down on paper")).font(.system(size: 15)) }
          .toggleStyle(.checkbox)
        Button(t("Ouvrir le portefeuille", "Open the wallet")) { model.enter() }.buttonStyle(.pill).disabled(!saved)
      }
    }
  }

  private var restoreForm: some View {
    Card {
      VStack(alignment: .leading, spacing: 14) {
        Text(t("Restaurer un portefeuille", "Restore a wallet")).font(.system(size: 20, weight: .medium))
        TextField(t("Vos 25 mots, séparés par des espaces", "Your 25 words, separated by spaces"), text: $mnemonic, axis: .vertical)
          .lineLimit(3 ... 5).font(.system(size: 14, design: .monospaced)).field()
          .autocorrectionDisabled()
          // Les 25 mots sont à l'écran : la fenêtre sort des captures, comme à la sauvegarde.
          .background(ScreenCaptureGuard())
        TextField(t("Hauteur de bloc de création (optionnel)", "Creation block height (optional)"), text: $height).field()
        Text(t("Sans elle, la première synchronisation peut durer des heures.", "Without it, the first sync can take hours."))
          .caption()
        passwordFields
        ErrorText(text: error)
        Button(busy ? t("Restauration…", "Restoring…") : t("Restaurer", "Restore")) { Task { await restore() } }
          .buttonStyle(.pill)
          .disabled(!passwordValid || busy || mnemonic.split(whereSeparator: \.isWhitespace).count != 25)
        Button(t("Retour", "Back")) { step = .choose; error = nil }.buttonStyle(.pillSecondary)
      }
    }
  }

  private func create() async {
    busy = true
    defer { busy = false }
    do {
      let words = try await model.create(password: password)
      password = ""; confirm = ""; error = nil
      step = .backup(words)
    } catch { self.error = error.localizedDescription }
  }

  private func restore() async {
    busy = true
    defer { busy = false }
    do {
      try await model.restore(mnemonic: mnemonic, password: password, height: Int(height) ?? 0)
      mnemonic = ""; password = ""; confirm = ""
    } catch { self.error = error.localizedDescription }
  }
}

struct UnlockView: View {
  @EnvironmentObject var model: AppModel
  @State private var password = ""
  @State private var busy = false
  @State private var error: String?
  @State private var showPassword = false
  @FocusState private var focused: Bool

  private var usePassword: Bool { showPassword || !model.touchIDReady }

  var body: some View {
    VStack(spacing: 18) {
      Logo(size: 44)
      Text(t("Bon retour", "Welcome back")).font(.system(size: 32, weight: .semibold)).padding(.top, 6)
      Text([model.walletName.isEmpty ? "Wallet" : model.walletName, model.net == "mainnet" ? nil : "stagenet", model.offline ? t("hors ligne", "offline") : nil]
        .compactMap { $0 }.joined(separator: " · "))
        .font(.system(size: 17)).foregroundStyle(Theme.secondary)
      if model.watching {
        Label(
          model.watchReceived == "0"
            ? t("La synchronisation continue", "Sync continues in the background")
            : t("Reçu pendant le verrouillage : \(amt(model.watchReceived)) XMR", "Received while locked: \(amt(model.watchReceived)) XMR"),
          systemImage: "arrow.triangle.2.circlepath")
          .font(.system(size: 13)).foregroundStyle(Theme.secondary)
      }
      if model.walletNames.count > 1 {
        Menu(t("Autre portefeuille", "Another wallet")) {
          ForEach(model.walletNames.filter { $0 != model.walletName }, id: \.self) { other in
            Button(model.walletTitle(other)) { Task { await model.switchWallet(other) } }
          }
        }
        .menuStyle(.borderlessButton).fixedSize().font(.system(size: 13))
      }

      if usePassword {
        SecureField(t("Mot de passe", "Password"), text: $password)
          .field()
          .focused($focused)
          .onSubmit { Task { await unlock() } }
          .padding(.top, 14)
        ErrorText(text: error)
        Button(busy ? t("Déverrouillage…", "Unlocking…") : t("Déverrouiller", "Unlock")) { Task { await unlock() } }
          .buttonStyle(.pill).disabled(password.isEmpty || busy)
        if model.touchIDReady {
          Button { showPassword = false; Task { await touchID() } } label: {
            Label(t("Utiliser Touch ID", "Use Touch ID"), systemImage: "touchid")
          }
          .buttonStyle(.pillSecondary)
        }
      } else {
        Button { Task { await touchID() } } label: {
          Image(systemName: "touchid")
            .font(.system(size: 46, weight: .light))
            .foregroundStyle(busy ? Theme.tertiary : Theme.accent)
            .frame(width: 96, height: 96)
            .background(Theme.control, in: Circle())
            .overlay(Circle().strokeBorder(Color.white.opacity(0.08)))
            .contentShape(Circle())
        }
        .buttonStyle(.plain)
        .disabled(busy)
        .padding(.top, 14)
        Text(busy ? t("Posez votre doigt sur Touch ID", "Place your finger on Touch ID") : t("Cliquez pour déverrouiller", "Click to unlock"))
          .font(.system(size: 15)).foregroundStyle(Theme.secondary)
        ErrorText(text: error)
        Button(t("Utiliser le mot de passe", "Use password")) { showPassword = true }
          .buttonStyle(.plain).font(.system(size: 13)).foregroundStyle(Theme.secondary)
          .padding(.top, 4)
      }
    }
    .frame(maxWidth: 340)
    .padding(30)
    // Touch ID ne se déclenche jamais seul : sa fenêtre passe au-dessus de tout, y compris quand
    // l'app se verrouille en arrière-plan. Il faut cliquer sur l'empreinte.
    .onAppear { focused = true }
    .onChange(of: showPassword) { _, now in if now { focused = true } }
  }

  private func touchID() async {
    guard !busy else { return }
    busy = true
    defer { busy = false }
    error = await model.unlockWithTouchID()
    if error != nil, !model.touchIDReady { showPassword = true }
  }

  private func unlock() async {
    guard !password.isEmpty, !busy else { return }
    busy = true
    defer { busy = false }
    do {
      try await model.unlock(password: password)
      error = nil
    } catch { self.error = error.localizedDescription }
    password = ""
  }
}
