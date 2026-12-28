/// Alertes reçues app fermée (`push_state` du serveur, src/server/push.rs).
library;

/// Ce que le serveur envoie à un appareil.
enum AlertLevel {
  critical('critical', 'Urgences', 'Chute, violence, appel à l\'aide, caméra sabotée, garde-fou qui coupe, essais de connexion en série…'),
  warning('warning', 'Tout ce qui cloche', 'Les urgences, plus les avertissements : appareil ou caméra hors ligne, consommation anormale, connexion refusée…');

  const AlertLevel(this.wire, this.label, this.detail);
  final String wire;
  final String label;
  final String detail;

  static AlertLevel of(Object? wire) => wire == warning.wire ? warning : critical;
}

/// Un appareil de ce compte qui reçoit les alertes.
class AlertsDevice {
  const AlertsDevice({required this.id, required this.client, required this.level, required this.current, this.since, this.last});
  final String id;
  final String client;
  final AlertLevel level;

  /// Celui-ci.
  final bool current;
  final DateTime? since;

  /// Dernière alerte acceptée par son service de notifications.
  final DateTime? last;

  static DateTime? _at(Object? v) => v is String ? DateTime.tryParse(v)?.toLocal() : null;

  static AlertsDevice? of(Object? v) => v is Map && v['id'] is String
      ? AlertsDevice(id: v['id'] as String, client: v['client'] is String ? v['client'] as String : '', level: AlertLevel.of(v['level']), current: v['current'] == true, since: _at(v['since']), last: _at(v['last']))
      : null;
}

class AlertsView {
  const AlertsView({required this.key, required this.devices});

  /// Clé publique du serveur, pour s'abonner.
  final String key;
  final List<AlertsDevice> devices;

  AlertsDevice? get current => devices.where((d) => d.current).firstOrNull;

  static AlertsView? of(Object? v) =>
      v is Map && v['key'] is String ? AlertsView(key: v['key'] as String, devices: [for (final d in v['devices'] is List ? v['devices'] as List : const []) ?AlertsDevice.of(d)]) : null;
}
