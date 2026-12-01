import Foundation

/// Langue de l'interface : français ou anglais.
enum L10n {
  /// Lu à chaque rendu ; mis à jour par `AppModel.language`.
  nonisolated(unsafe) static var french = resolve("system")

  /// "system" suit la langue préférée du Mac ; tout ce qui n'est pas du français donne l'anglais.
  static func resolve(_ choice: String) -> Bool {
    switch choice {
    case "fr": return true
    case "en": return false
    default: return Locale.preferredLanguages.first?.lowercased().hasPrefix("fr") ?? false
    }
  }

  static var code: String { french ? "fr" : "en" }
  static var locale: Locale { Locale(identifier: french ? "fr_FR" : "en_US") }
}

/// Texte de l'interface dans la langue courante.
func t(_ fr: String, _ en: String) -> String {
  L10n.french ? fr : en
}
