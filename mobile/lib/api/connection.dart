/// Ouverture du canal TLS + WebSocket, avec la règle de certificat du client de bureau
/// (`src/client/conn.rs`) : un certificat signé par une autorité reconnue pour son nom est accepté
/// (Let's Encrypt derrière nginx) ; sinon, seulement s'il a l'empreinte retenue pour ce serveur.
/// Inconnu : son empreinte remonte, à comparer avant de l'accepter. Différent : alerte.
library;

import 'dart:async';
import 'dart:io';

import 'protocol.dart';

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

/// Ouvre le canal. Renvoie la WebSocket et l'empreinte vue (vide : certificat d'autorité).
Future<(WebSocket, String)> openSocket(Endpoint ep, String? pin, {Duration timeout = const Duration(seconds: 12)}) async {
  String? seen;
  final http = HttpClient()
    ..connectionTimeout = const Duration(seconds: 10)
    ..badCertificateCallback = (X509Certificate cert, String host, int port) {
      final fp = fingerprintOf(cert.der);
      seen = fp;
      return acceptCertificate(fp, pin);
    };
  try {
    // La WebSocket, une fois ouverte, ne dépend plus du client HTTP (socket détaché).
    final ws = await WebSocket.connect(ep.wsUri.toString(), customClient: http, compression: CompressionOptions.compressionOff).timeout(timeout);
    ws.pingInterval = const Duration(seconds: 25);
    return (ws, seen ?? '');
  } catch (e) {
    http.close(force: true);
    throw _failure(e, seen, pin);
  }
}

LinkFailure _failure(Object e, String? seen, String? pin) => switch (e) {
      LinkFailure f => f,
      TimeoutException() => const NetworkFailure('délai dépassé'),
      // Poignée de main refusée (HandshakeException en est une).
      TlsException(:final message) => certificateFailure(seen, pin) ?? NetworkFailure('TLS : $message'),
      SocketException(:final osError, :final message) => NetworkFailure((osError?.message.isNotEmpty ?? false) ? osError!.message : message),
      WebSocketException(:final message) => NetworkFailure(message),
      HttpException(:final message) => NetworkFailure(message),
      _ => NetworkFailure('$e'),
    };
