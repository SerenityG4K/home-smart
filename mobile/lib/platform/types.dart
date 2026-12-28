/// Ce que l'app demande à la machine : canal vers le serveur, fichiers, alertes. Deux versions :
/// téléphone (`platform_io.dart`) et navigateur (`platform_web.dart`).
library;

import 'dart:typed_data';

/// Canal ouvert avec le serveur (WebSocket).
abstract class ServerLink {
  /// `String` (JSON) ou `Uint8List` (images, son, fichiers). Se termine quand le canal se ferme.
  Stream<Object?> get messages;

  /// Pourquoi le canal s'est fermé, si le serveur l'a dit.
  String? get closeReason;
  void send(String text);
  Future<void> close();
}

/// Fichier du serveur en cours de réception. Les morceaux portent leur position.
abstract class Download {
  void write(int offset, Uint8List data);
  Future<SavedFile> finish();

  /// Abandonné : rien ne reste.
  Future<void> abandon();
}

/// Fichier reçu.
abstract class SavedFile {
  String get name;
  Future<Uint8List> read();

  /// Le propose : feuille de partage du téléphone, ou téléchargement du navigateur.
  Future<void> offer(String? title);
}

/// Pourquoi cet appareil ne peut pas recevoir d'alertes quand l'app est fermée.
enum AlertsBlock {
  /// App installée depuis un fichier : les alertes passent par l'app web.
  native,

  /// iPhone, iPad : seulement une fois l'app web posée sur l'écran d'accueil.
  install,

  /// Le navigateur ne connaît pas les notifications.
  browser,

  /// Certificat que le navigateur ne reconnaît pas : il refuse le module des notifications.
  certificate,

  /// Refusées dans les réglages du navigateur ou du téléphone.
  denied,
}

/// Abonnement du navigateur : adresse chez son service de notifications, et clés de chiffrement
/// (seul cet appareil peut lire les alertes).
class PushKeys {
  const PushKeys(this.endpoint, this.p256dh, this.auth);
  final String endpoint;
  final String p256dh;
  final String auth;
}

/// Les alertes n'ont pas pu être activées.
class AlertsFailure implements Exception {
  const AlertsFailure(this.message, [this.block]);
  final String message;
  final AlertsBlock? block;
  @override
  String toString() => message;
}

/// Notifications de cet appareil, app fermée.
abstract class DeviceAlerts {
  /// Ce qui empêche les alertes (`null` : rien).
  Future<AlertsBlock?> blocked();

  /// Abonnement en cours, s'il y en a un.
  Future<PushKeys?> current();

  /// Demande l'accord puis s'abonne avec la clé publique du serveur. À appeler depuis un appui :
  /// les navigateurs refusent la demande sinon. Lance `AlertsFailure`.
  Future<PushKeys> enable(String serverKey);
  Future<void> disable();

  /// Une notification a été touchée alors que l'app était ouverte.
  Stream<void> get opened;

  /// L'app est à l'écran : la pastille de son icône s'efface.
  void clearBadge();
}
