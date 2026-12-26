/// Réseaux que HomeSmart parle lui-même (Zigbee, Z-Wave, Matter, MQTT), côté téléphone. Leurs
/// appareils ont la forme de `HaDevice`. Même forme que `src/native/mod.rs`.
library;

String _str(Object? v) => v is String ? v : '';
List<Map<String, Object?>> _maps(Object? v) => [for (final e in v is List ? v : const []) if (e is Map) e.cast<String, Object?>()];

/// Les protocoles connus de cette version de l'app ; un serveur plus récent peut en avoir d'autres.
enum Protocol {
  zigbee('Zigbee', 'zb-'),
  zwave('Z-Wave', 'zw-'),
  matter('Matter', 'mt-'),
  mqtt('MQTT', 'mq-');

  const Protocol(this.label, this.prefix);
  final String label;

  /// Début des identifiants de ses appareils.
  final String prefix;

  /// Demande une clé radio, ou un pont réseau.
  bool get needsStick => this == zigbee || this == zwave;

  /// Un appareil n'en part que si on appuie sur son bouton.
  bool get leavesByHand => this == zwave;

  /// Un appareil s'ajoute avec un code qu'il donne, un à la fois.
  bool get needsCode => this == matter;

  /// Le pont Matter par lequel passe cet appareil : ils ne se retirent qu'ensemble.
  static String? bridgeOf(String device) {
    final cut = device.startsWith(matter.prefix) ? device.indexOf('-', matter.prefix.length) : -1;
    return cut < 0 ? null : device.substring(0, cut);
  }

  static Protocol? named(Object? id) => values.where((p) => p.name == id).firstOrNull;
  static Protocol? of(String device) => values.where((p) => device.startsWith(p.prefix)).firstOrNull;
}

/// Une clé branchée au serveur.
class NetPort {
  const NetPort(this.path, this.name, this.guess);
  final String path;
  final String name;
  final Protocol? guess;

  static List<NetPort> list(Object? v) => [for (final p in _maps(v)) NetPort(_str(p['path']), _str(p['name']), Protocol.named(p['guess']))];
}

/// Un appareil en cours d'ajout.
class NetFound {
  const NetFound({required this.device, required this.name, required this.step, required this.done, required this.failed});
  final String device;
  final String name;
  final String step;
  final bool done;
  final bool failed;
}

/// Ajout d'appareils en cours.
class NetPairing {
  const NetPairing({this.left = 0, this.found = const [], this.question = '', this.questionKind = '', this.hint = '', this.removing = false});

  /// Secondes restantes ; 0 : terminé.
  final int left;
  final List<NetFound> found;

  /// Vide : rien à demander.
  final String question;

  /// text | yes
  final String questionKind;
  final String hint;
  final bool removing;

  factory NetPairing.fromJson(Object? v) {
    if (v is! Map) {
      return const NetPairing();
    }
    final ask = v['ask'] is Map ? v['ask'] as Map : const {};
    return NetPairing(
      left: v['left'] is num ? (v['left'] as num).toInt() : 0,
      found: [
        for (final f in _maps(v['found'])) NetFound(device: _str(f['device']), name: _str(f['name']), step: _str(f['step']), done: f['done'] == true, failed: f['failed'] == true),
      ],
      question: _str(ask['text']),
      questionKind: _str(ask['kind']),
      hint: _str(ask['hint']),
      removing: v['removing'] == true,
    );
  }
}

/// L'état d'un réseau.
class NetView {
  const NetView({required this.protocol, this.state = 'absent', this.error = '', this.port = '', this.user = '', this.info = const [], this.pairing = const NetPairing(), this.devices = 0, this.regions = const []});
  final Protocol protocol;

  /// absent | starting | ready | failed
  final String state;
  final String error;
  final String port;

  /// Utilisateur du serveur MQTT de la maison.
  final String user;
  final List<(String, String)> info;
  final NetPairing pairing;
  final int devices;

  /// Régions radio que la clé sait prendre ; vide : rien à choisir.
  final List<String> regions;

  /// L'actuelle.
  String get region => regions.isEmpty ? '' : info.where((i) => i.$1 == regionLabel).firstOrNull?.$2 ?? '';
  static const regionLabel = 'Région radio';

  static List<NetView> list(Object? v) => [
        for (final j in _maps(v))
          if (Protocol.named(j['protocol']) case final p?)
            NetView(
              protocol: p,
              state: _str(j['state']),
              error: _str(j['error']),
              port: _str(j['port']),
              user: _str(j['user']),
              info: [for (final i in _maps(j['info'])) (_str(i['label']), _str(i['text']))],
              pairing: NetPairing.fromJson(j['pairing']),
              devices: j['devices'] is num ? (j['devices'] as num).toInt() : 0,
              regions: [if (j['regions'] case final List<dynamic> l) for (final r in l) if (r is String) r],
            ),
      ];
}
