/// Pourquoi une connexion au serveur n'aboutit pas, et la règle des certificats que le système ne
/// reconnaît pas (le canal lui-même s'ouvre dans `platform/`).
library;

/// Pourquoi la connexion n'a pas abouti.
sealed class LinkFailure implements Exception {
  const LinkFailure();
}

/// Serveur éteint ou injoignable (on réessaie).
class NetworkFailure extends LinkFailure {
  const NetworkFailure(this.message);
  final String message;
  @override
  String toString() => message;
}

/// Certificat inconnu : son empreinte, à faire confirmer.
class UntrustedFailure extends LinkFailure {
  const UntrustedFailure(this.fingerprint);
  final String fingerprint;
  @override
  String toString() => 'Certificat du serveur inconnu ($fingerprint)';
}

/// Certificat différent de celui retenu : attaque possible, ou certificat refait.
class ChangedFailure extends LinkFailure {
  const ChangedFailure(this.expected, this.seen);
  final String expected;
  final String seen;
  @override
  String toString() => 'Le certificat du serveur a changé';
}

/// Décision sur un certificat que le système ne reconnaît pas (fonction pure, testée).
bool acceptCertificate(String seen, String? pin) => pin != null && seen == pin;

/// Échec d'une connexion dont on a vu le certificat : inconnu ou changé.
LinkFailure? certificateFailure(String? seen, String? pin) {
  if (seen == null) {
    return null;
  }
  if (pin == null) {
    return UntrustedFailure(seen);
  }
  if (seen != pin) {
    return ChangedFailure(pin, seen);
  }
  return null;
}
