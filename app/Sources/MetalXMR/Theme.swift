import SwiftUI

enum Theme {
  static let background = Color(red: 0.039, green: 0.043, blue: 0.055)
  static let glow = Color(red: 0.07, green: 0.12, blue: 0.24)
  static let card = Color.white.opacity(0.055)
  static let cardStroke = Color.white.opacity(0.06)
  static let control = Color.white.opacity(0.09)
  static let secondary = Color.white.opacity(0.55)
  static let tertiary = Color.white.opacity(0.32)
  static let accent = Color(red: 1.0, green: 0.45, blue: 0.10)
  static let good = Color(red: 0.25, green: 0.62, blue: 1.0)
  static let warn = Color(red: 1.0, green: 0.76, blue: 0.18)
  static let column: CGFloat = 520
}

/// Fond : noir bleuté avec un halo bleu nuit qui descend du haut de la fenêtre.
struct GlowBackground: View {
  var body: some View {
    ZStack {
      Theme.background
      RadialGradient(
        colors: [Theme.glow.opacity(0.95), Theme.glow.opacity(0.35), .clear],
        center: UnitPoint(x: 0.5, y: 0.08), startRadius: 0, endRadius: 520)
      LinearGradient(colors: [.black.opacity(0.35), .clear], startPoint: .top, endPoint: UnitPoint(x: 0.5, y: 0.18))
    }
    .ignoresSafeArea()
  }
}

/// Carte sombre très arrondie.
struct Card<Content: View>: View {
  var padding: CGFloat = 20
  @ViewBuilder var content: Content
  var body: some View {
    content
      .padding(padding)
      .frame(maxWidth: .infinity, alignment: .leading)
      .background(Theme.card, in: RoundedRectangle(cornerRadius: 28, style: .continuous))
      .overlay(RoundedRectangle(cornerRadius: 28, style: .continuous).strokeBorder(Theme.cardStroke))
  }
}

/// Carte mise en avant : liseré dégradé, reflet chaud en haut, bleu lavande en bas.
struct GlowCard<Content: View>: View {
  @ViewBuilder var content: Content
  var body: some View {
    let shape = RoundedRectangle(cornerRadius: 30, style: .continuous)
    content
      .padding(20)
      .frame(maxWidth: .infinity, alignment: .leading)
      .background(
        LinearGradient(colors: [Color.white.opacity(0.075), Color.white.opacity(0.035)], startPoint: .top, endPoint: .bottom),
        in: shape
      )
      .overlay(
        shape.strokeBorder(
          AngularGradient(
            stops: [
              .init(color: Color.white.opacity(0.07), location: 0.00),
              .init(color: Color(red: 0.55, green: 0.62, blue: 1.0).opacity(0.75), location: 0.22),
              .init(color: Color(red: 0.62, green: 0.50, blue: 0.95).opacity(0.55), location: 0.36),
              .init(color: Color.white.opacity(0.07), location: 0.52),
              .init(color: Color(red: 1.0, green: 0.62, blue: 0.38).opacity(0.85), location: 0.75),
              .init(color: Color.white.opacity(0.07), location: 0.90),
              .init(color: Color.white.opacity(0.07), location: 1.00),
            ], center: .center),
          lineWidth: 1.2)
      )
  }
}

/// Bouton « pilule » : blanc plein (principal) ou verre sombre (secondaire).
struct PillButtonStyle: ButtonStyle {
  var primary = true
  var compact = false
  /// Force la pleine largeur même en version compacte.
  var stretch = false
  @Environment(\.isEnabled) private var enabled

  func makeBody(configuration: Configuration) -> some View {
    configuration.label
      .font(.system(size: compact ? 14 : 17, weight: .medium))
      .foregroundStyle(primary ? Color.black : Color.white)
      .padding(.vertical, compact ? 9 : 15)
      .padding(.horizontal, compact ? 16 : 22)
      .frame(maxWidth: (compact && !stretch) ? nil : .infinity)
      .background(primary ? Color.white : Theme.control, in: Capsule())
      .opacity(enabled ? (configuration.isPressed ? 0.75 : 1) : 0.35)
      .scaleEffect(configuration.isPressed ? 0.985 : 1)
      .animation(.easeOut(duration: 0.12), value: configuration.isPressed)
      .contentShape(Capsule())
  }
}

extension ButtonStyle where Self == PillButtonStyle {
  static var pill: PillButtonStyle { PillButtonStyle() }
  static var pillSecondary: PillButtonStyle { PillButtonStyle(primary: false) }
  static var pillSmall: PillButtonStyle { PillButtonStyle(primary: false, compact: true) }
  static var pillSmallPrimary: PillButtonStyle { PillButtonStyle(primary: true, compact: true) }
}

/// Bouton d'action rond avec son libellé dessous.
struct CircleAction: View {
  let icon: String
  let label: String
  var active = false
  let action: () -> Void
  @State private var hovering = false

  var body: some View {
    Button(action: action) {
      VStack(spacing: 12) {
        Image(systemName: icon)
          .font(.system(size: 22, weight: .medium))
          .foregroundStyle(active ? Color.black : Color.white)
          .frame(width: 68, height: 68)
          .background(active ? Color.white : Color.white.opacity(hovering ? 0.14 : 0.09), in: Circle())
          .overlay(Circle().strokeBorder(Color.white.opacity(0.07)))
        Text(label).font(.system(size: 15, weight: .medium))
      }
      .frame(maxWidth: .infinity)
      .contentShape(Rectangle())
    }
    .buttonStyle(.plain)
    .onHover { hovering = $0 }
  }
}

/// Petit bouton rond de barre supérieure.
struct IconButton: View {
  let icon: String
  var help = ""
  let action: () -> Void
  var body: some View {
    Button(action: action) {
      Image(systemName: icon)
        .font(.system(size: 16, weight: .medium))
        .frame(width: 38, height: 38)
        .background(Theme.control, in: Circle())
        .contentShape(Circle())
    }
    .buttonStyle(.plain)
    .help(help)
  }
}

/// Sélecteur à segments en capsules.
struct Segments<Value: Hashable>: View {
  @Binding var selection: Value
  let options: [(Value, String)]
  var disabled = false

  var body: some View {
    HStack(spacing: 4) {
      ForEach(options, id: \.0) { value, label in
        Button { selection = value } label: {
          Text(label)
            .font(.system(size: 14, weight: .medium))
            .foregroundStyle(selection == value ? Color.black : Color.white.opacity(0.8))
            .padding(.vertical, 9)
            .frame(maxWidth: .infinity)
            .background(selection == value ? Color.white : .clear, in: Capsule())
            .contentShape(Capsule())
        }
        .buttonStyle(.plain)
      }
    }
    .padding(4)
    .background(Theme.control, in: Capsule())
    .opacity(disabled ? 0.45 : 1)
    .disabled(disabled)
  }
}

extension View {
  /// Champ de saisie sombre et arrondi.
  func field() -> some View {
    self
      .textFieldStyle(.plain)
      .font(.system(size: 15))
      .padding(.horizontal, 16).padding(.vertical, 13)
      .background(Color.white.opacity(0.07), in: RoundedRectangle(cornerRadius: 16, style: .continuous))
      .overlay(RoundedRectangle(cornerRadius: 16, style: .continuous).strokeBorder(Color.white.opacity(0.06)))
  }

  func caption() -> some View {
    self.font(.system(size: 13)).foregroundStyle(Theme.secondary).fixedSize(horizontal: false, vertical: true)
  }
}

/// Bouton « i » : l'explication détaillée s'ouvre à la demande au lieu d'occuper l'écran.
struct InfoButton: View {
  let text: String
  @State private var shown = false

  var body: some View {
    Button { shown.toggle() } label: {
      Image(systemName: "info.circle").font(.system(size: 13)).foregroundStyle(Theme.tertiary)
    }
    .buttonStyle(.plain)
    .accessibilityLabel(t("En savoir plus", "Learn more"))
    .popover(isPresented: $shown, arrowEdge: .bottom) {
      Text(text)
        .font(.system(size: 13)).lineSpacing(3)
        .fixedSize(horizontal: false, vertical: true)
        .frame(width: 320, alignment: .leading)
        .padding(16)
    }
  }
}

/// Titre de carte, avec son explication derrière un bouton « i ».
struct CardTitle: View {
  let title: String
  var info: String?

  init(_ title: String, info: String? = nil) {
    self.title = title
    self.info = info
  }

  var body: some View {
    HStack(spacing: 7) {
      Text(title).font(.system(size: 15, weight: .medium))
      if let info { InfoButton(text: info) }
    }
  }
}

struct ErrorText: View {
  let text: String?
  var body: some View {
    if let text {
      Label(text, systemImage: "exclamationmark.triangle.fill")
        .font(.system(size: 13))
        .foregroundStyle(Theme.warn)
        .fixedSize(horizontal: false, vertical: true)
    }
  }
}

/// Montant : partie entière en grand, décimales plus petites, virgule française.
struct AmountText: View {
  let amount: String
  var unit = "XMR"
  var size: CGFloat = 68
  var unitScale: CGFloat = 0.52

  var body: some View {
    let parts = amount.split(separator: ".", maxSplits: 1).map(String.init)
    HStack(alignment: .firstTextBaseline, spacing: 0) {
      Text(parts.first ?? "0").font(.system(size: size, weight: .semibold))
      if parts.count > 1 {
        Text("\(L10n.french ? "," : ".")\(parts[1])").font(.system(size: size * unitScale, weight: .semibold))
      }
      Text(" \(unit)").font(.system(size: size * unitScale, weight: .semibold)).foregroundStyle(Theme.secondary)
    }
    .monospacedDigit()
    .lineLimit(1)
    .minimumScaleFactor(0.4)
    .textSelection(.enabled)
  }
}

/// Montant affiché avec le séparateur décimal de la langue ("1.5" → "1,5" en français).
func amt(_ amount: String) -> String {
  L10n.french ? amount.replacingOccurrences(of: ".", with: ",") : amount
}

func copyToClipboard(_ text: String) {
  NSPasteboard.general.clearContents()
  NSPasteboard.general.setString(text, forType: .string)
}

/// Exclut la fenêtre des captures d'écran tant que la vue est affichée (phrase secrète).
struct ScreenCaptureGuard: NSViewRepresentable {
  /// La protection suit la vue : posée à l'instant où elle entre dans une fenêtre (jamais « un peu
  /// plus tard », quand la fenêtre n'est peut-être pas encore connue), levée quand elle en sort.
  final class GuardView: NSView {
    /// Nombre de gardes actives par fenêtre : la protection ne tombe qu'avec la dernière.
    private static var active: [ObjectIdentifier: Int] = [:]

    override func viewDidMoveToWindow() {
      super.viewDidMoveToWindow()
      guard let window else { return }
      Self.active[ObjectIdentifier(window), default: 0] += 1
      window.sharingType = .none
    }

    override func viewWillMove(toWindow newWindow: NSWindow?) {
      if let window, newWindow !== window {
        let id = ObjectIdentifier(window)
        let left = (Self.active[id] ?? 1) - 1
        Self.active[id] = left > 0 ? left : nil
        if left <= 0 { window.sharingType = .readOnly }
      }
      super.viewWillMove(toWindow: newWindow)
    }
  }

  func makeNSView(context: Context) -> GuardView { GuardView() }
  func updateNSView(_ nsView: GuardView, context: Context) {}
}

struct MnemonicGrid: View {
  let words: [String]
  var body: some View {
    LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: 8), count: 4), spacing: 8) {
      ForEach(Array(words.enumerated()), id: \.offset) { index, word in
        HStack(spacing: 6) {
          Text("\(index + 1)").font(.system(size: 11).monospacedDigit()).foregroundStyle(Theme.tertiary)
            .frame(width: 16, alignment: .trailing)
          Text(word).font(.system(size: 14, design: .monospaced))
          Spacer(minLength: 0)
        }
        .padding(.vertical, 8).padding(.horizontal, 10)
        .background(Color.white.opacity(0.07), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
      }
    }
    .background(ScreenCaptureGuard())
  }
}

/// Marque MetalXMR : un X formé de deux capsules croisées.
/// Logo Monero, le même que l'icône de l'app (app/Icon/render.swift) : disque orange en haut,
/// gris en bas, le M laissé en creux.
struct Logo: View {
  var size: CGFloat = 26

  var body: some View {
    Canvas { context, canvas in
      // Repère d'origine du logo : un disque de 3756 de diamètre.
      let k = canvas.width / 3756
      context.clip(to: Path(ellipseIn: CGRect(origin: .zero, size: canvas)))
      func fill(_ points: [(CGFloat, CGFloat)], _ color: Color) {
        var path = Path()
        path.addLines(points.map { CGPoint(x: $0.0 * k, y: $0.1 * k) })
        path.closeSubpath()
        context.fill(path, with: .color(color))
      }
      fill([(0, 0), (3756, 0), (3756, 2471), (3099, 2471), (3099, 891), (1878, 2112),
            (657, 891), (657, 2471), (0, 2471)], Color(red: 0.949, green: 0.408, blue: 0.133))
      fill([(0, 2854), (1064, 2854), (1064, 1859), (1878, 2673), (2692, 1859),
            (2692, 2854), (3756, 2854), (3756, 3756), (0, 3756)], Color(red: 0.302, green: 0.302, blue: 0.302))
    }
    .frame(width: size, height: size)
    .accessibilityLabel("MetalXMR")
  }
}
