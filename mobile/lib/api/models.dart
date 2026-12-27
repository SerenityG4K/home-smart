/// Données reçues du serveur (JSON), sous une forme commode pour l'interface.
library;

import 'recording.dart';

double? _num(Object? v) => v is num ? v.toDouble() : null;
int? _int(Object? v) => v is num ? v.toInt() : null;
String? _str(Object? v) => v is String ? v : null;
bool? _bool(Object? v) => v is bool ? v : null;
List<Object?> _list(Object? v) => v is List ? v : const [];
Map<String, Object?> _map(Object? v) => v is Map ? v.cast<String, Object?>() : const {};

/// Droits d'un compte.
abstract final class Perm {
  static const view = 'view';
  static const control = 'control';
  static const cameras = 'cameras';
  static const settings = 'settings';
  static const security = 'security';
}

class ServerInfo {
  const ServerInfo({required this.version, required this.protocol, required this.host, required this.demo});
  final String version;
  final int protocol;
  final String host;
  final bool demo;

  factory ServerInfo.fromJson(Map<String, Object?> j) =>
      ServerInfo(version: _str(j['version']) ?? '', protocol: _int(j['protocol']) ?? 0, host: _str(j['host']) ?? '', demo: _bool(j['demo']) ?? false);
}

/// Session ouverte (`welcome`).
class Welcome {
  const Welcome({required this.user, required this.token, required this.perms, required this.defaultCredentials, required this.server, required this.session, this.mfa = false});
  final String user;
  final String token;
  final List<String> perms;
  final bool defaultCredentials;

  /// Double authentification activée sur ce compte.
  final bool mfa;
  final ServerInfo server;
  final String session;

  factory Welcome.fromJson(Map<String, Object?> j) => Welcome(
        user: _str(j['user']) ?? '',
        token: _str(j['token']) ?? '',
        perms: [for (final p in _list(j['perms'])) if (p is String) p],
        defaultCredentials: _bool(j['default_credentials']) ?? false,
        server: ServerInfo.fromJson(_map(j['server'])),
        session: _str(j['session']) ?? '',
        mfa: _bool(j['mfa']) ?? false,
      );

  Welcome copyWith({String? user, List<String>? perms, bool? defaultCredentials}) => Welcome(
        user: user ?? this.user,
        token: token,
        perms: perms ?? this.perms,
        defaultCredentials: defaultCredentials ?? this.defaultCredentials,
        server: server,
        session: session,
        mfa: mfa,
      );

  bool can(String perm) => perms.contains(perm);
}

/// Une sortie marche/arrêt.
class Output {
  const Output({required this.dp, required this.label, required this.on});
  final String dp;
  final String label;
  final bool on;

  factory Output.fromJson(Map<String, Object?> j) => Output(dp: _str(j['dp']) ?? '', label: _str(j['label']) ?? '', on: _bool(j['on']) ?? false);
}

/// Réglage numérique brut (luminosité).
class RangeValue {
  const RangeValue({required this.dp, required this.value, required this.min, required this.max});
  final String dp;
  final double value;
  final double min;
  final double max;

  static RangeValue? fromJson(Object? v) {
    final j = _map(v);
    if (j.isEmpty) {
      return null;
    }
    return RangeValue(dp: _str(j['dp']) ?? '', value: _num(j['value']) ?? 0, min: _num(j['min']) ?? 0, max: _num(j['max']) ?? 100);
  }
}

/// Volet.
class CoverInfo {
  const CoverInfo({required this.dp, this.state, this.position, this.positionDp});
  final String dp;
  final String? state;
  final double? position;
  final String? positionDp;

  static CoverInfo? fromJson(Object? v) {
    final j = _map(v);
    if (j.isEmpty) {
      return null;
    }
    return CoverInfo(dp: _str(j['dp']) ?? '1', state: _str(j['state']), position: _num(j['position']), positionDp: _str(j['position_dp']));
  }
}

/// Appareil déjà interprété par le serveur (`devices_brief`).
class DeviceBrief {
  const DeviceBrief({
    required this.id,
    required this.name,
    this.room,
    required this.kind,
    required this.kindLabel,
    required this.online,
    this.error,
    required this.summary,
    required this.on,
    required this.outputs,
    this.powerW,
    this.currentA,
    this.voltageV,
    this.todayWh,
    this.brightness,
    this.cover,
    this.countdownLeft,
    this.onForS,
    required this.faults,
    required this.powersPc,
    required this.confirmOn,
  });

  final String id;
  final String name;
  final String? room;

  /// `plug`, `switch`, `light`, `cover`, `vacuum`, `generic`.
  final String kind;
  final String kindLabel;
  final bool online;
  final String? error;
  final String summary;
  final bool on;
  final List<Output> outputs;
  final double? powerW;
  final double? currentA;
  final double? voltageV;
  final double? todayWh;
  final RangeValue? brightness;
  final CoverInfo? cover;
  final int? countdownLeft;
  final int? onForS;
  final List<String> faults;
  final bool powersPc;
  final bool confirmOn;

  factory DeviceBrief.fromJson(Map<String, Object?> j) => DeviceBrief(
        id: _str(j['id']) ?? '',
        name: _str(j['name']) ?? '',
        room: _str(j['room']),
        kind: _str(j['kind']) ?? 'generic',
        kindLabel: _str(j['kind_label']) ?? 'Appareil',
        online: _bool(j['online']) ?? false,
        error: _str(j['error']),
        summary: _str(j['summary']) ?? '',
        on: _bool(j['on']) ?? false,
        outputs: [for (final o in _list(j['outputs'])) Output.fromJson(_map(o))],
        powerW: _num(j['power_w']),
        currentA: _num(j['current_a']),
        voltageV: _num(j['voltage_v']),
        todayWh: _num(j['today_wh']),
        brightness: RangeValue.fromJson(j['brightness']),
        cover: CoverInfo.fromJson(j['cover']),
        countdownLeft: _int(j['countdown_left']),
        onForS: _int(j['on_for_s']),
        faults: [for (final f in _list(j['faults'])) if (f is String) f],
        powersPc: _bool(j['powers_pc']) ?? false,
        confirmOn: _bool(j['confirm_on']) ?? false,
      );
}

class Preset {
  const Preset(this.token, this.name);
  final String token;
  final String name;
}

/// Caméra (partie de `CameraView` utile à l'app).
class CameraInfo {
  const CameraInfo({
    required this.id,
    required this.name,
    this.room,
    this.online,
    this.streaming,
    this.error,
    this.notice,
    this.ptz,
    required this.presets,
    this.homeSupported,
    required this.mainUnavailable,
    required this.waitingRetry,
    this.rec = const RecordInfo(),
  });

  final String id;
  final String name;
  final String? room;
  final bool? online;

  /// Flux ouvert : `sub`, `main`, ou aucun.
  final String? streaming;
  final String? error;
  final String? notice;
  final bool? ptz;
  final List<Preset> presets;
  final bool? homeSupported;
  final bool mainUnavailable;
  final bool waitingRetry;

  /// Enregistrement sur le disque de HomeSmart.
  final RecordInfo rec;

  factory CameraInfo.fromJson(Map<String, Object?> j) => CameraInfo(
        id: _str(j['id']) ?? '',
        name: _str(j['name']) ?? '',
        room: _str(j['room']),
        online: _bool(j['online']),
        streaming: _str(j['streaming']),
        error: _str(j['error']),
        notice: _str(j['notice']),
        ptz: _bool(j['ptz']),
        presets: [
          for (final p in _list(j['presets']))
            if (p is Map) Preset(_str(p['token']) ?? '', _str(p['name']) ?? ''),
        ],
        homeSupported: _bool(j['home_supported']),
        mainUnavailable: _bool(j['main_unavailable']) ?? false,
        waitingRetry: _bool(j['waiting_retry']) ?? false,
        rec: RecordInfo.fromJson(j['rec']),
      );
}

/// Gravité d'une entrée du journal.
enum Level {
  info,
  warning,
  critical;

  static Level parse(Object? v) => switch (v) {
        'Warning' => Level.warning,
        'Critical' => Level.critical,
        _ => Level.info,
      };
}

/// Origine d'une entrée du journal (libellés de `journal::Source::label`).
String sourceLabel(String source) => switch (source) {
      'User' => 'Toi',
      'Cli' => 'Ligne de commande',
      'Schedule' => 'Programme',
      'Guard' => 'Garde-fou',
      'Device' => 'Appareil',
      'System' => 'Système',
      'Vision' => 'Vision IA',
      'Listen' => 'Écoute IA',
      'Scenario' => 'Scénario',
      'Security' => 'Sécurité',
      _ => source,
    };

/// Une entrée du journal.
class JournalEntry {
  const JournalEntry({required this.id, required this.at, required this.level, required this.source, required this.device, required this.deviceName, required this.message, required this.by});

  final int id;
  final DateTime at;
  final Level level;
  final String source;
  final String device;
  final String deviceName;
  final String message;

  /// Auteur sur le serveur : « admin · 192.168.1.20 · HomeSmart Mobile (…) ».
  final String by;

  bool get important => level != Level.info;

  static final _found = RegExp(r'^Nouvel appareil détecté sur le Wi-Fi : \S+ \((.+), protocole .+\)$');

  /// Le message tel qu'on l'affiche : un appareil inconnu qui s'annonce y perd son identifiant
  /// technique (le journal du serveur, lui, le garde).
  String get shown {
    final ip = _found.firstMatch(message)?.group(1);
    return ip == null ? message : 'Nouvel appareil détecté sur le Wi-Fi · $ip';
  }

  /// Qui : l'auteur s'il est connu, sinon l'origine.
  String get who => by.isNotEmpty ? by : sourceLabel(source);

  /// `[id, entrée]`, comme l'envoie `journal_sync`.
  static JournalEntry? fromPair(Object? pair) {
    final p = _list(pair);
    if (p.length != 2) {
      return null;
    }
    final j = _map(p[1]);
    final at = DateTime.tryParse(_str(j['at']) ?? '');
    if (at == null) {
      return null;
    }
    return JournalEntry(
      id: _int(p[0]) ?? 0,
      at: at.toLocal(),
      level: Level.parse(j['level']),
      source: _str(j['source']) ?? '',
      device: _str(j['device']) ?? '',
      deviceName: _str(j['device_name']) ?? '',
      message: _str(j['message']) ?? '',
      by: _str(j['by']) ?? '',
    );
  }
}

/// Réponse de `journal_sync`.
class JournalDelta {
  const JournalDelta({required this.reset, required this.lastId, required this.entries});
  final bool reset;
  final int lastId;

  /// Les plus récentes d'abord.
  final List<JournalEntry> entries;

  factory JournalDelta.fromJson(Map<String, Object?> j) => JournalDelta(
        reset: _bool(j['reset']) ?? true,
        lastId: _int(j['last_id']) ?? 0,
        entries: [for (final e in _list(j['entries'])) ?JournalEntry.fromPair(e)],
      );
}

/// Freebox associée au serveur (lecture `freebox`).
class FreeboxInfo {
  const FreeboxInfo({
    this.online = false,
    this.revoked = false,
    this.rebooting = false,
    this.model = '',
    this.up = false,
    this.rateDown = 0,
    this.rateUp = 0,
    this.wifi,
    this.wifiPlannedOff = false,
    this.canChange = false,
    this.devicesActive = 0,
    this.devicesError,
    this.missedCalls = 0,
  });
  final bool online;

  /// Accès retiré dans Freebox OS.
  final bool revoked;
  final bool rebooting;
  final String model;

  /// La box a Internet.
  final bool up;

  /// Débit en cours, en octets par seconde.
  final int rateDown;
  final int rateUp;

  /// Wi-Fi allumé ; `null` tant qu'il n'est pas lu.
  final bool? wifi;
  final bool wifiPlannedOff;

  /// La permission de modifier les réglages est donnée dans Freebox OS.
  final bool canChange;
  final int devicesActive;
  final String? devicesError;
  final int missedCalls;

  factory FreeboxInfo.fromJson(Object? value) {
    final j = _map(value);
    final c = _map(j['connection']);
    final w = _map(j['wifi']);
    return FreeboxInfo(
      online: _bool(j['online']) ?? false,
      revoked: _bool(j['revoked']) ?? false,
      rebooting: _bool(j['rebooting']) ?? false,
      model: _str(j['model']) ?? '',
      up: _bool(c['up']) ?? false,
      rateDown: _int(c['rate_down']) ?? 0,
      rateUp: _int(c['rate_up']) ?? 0,
      wifi: _bool(w['enabled']),
      wifiPlannedOff: _bool(w['planned_off']) ?? false,
      canChange: _bool(_map(j['rights'])['settings']) ?? false,
      devicesActive: _int(j['devices_active']) ?? 0,
      devicesError: _str(j['devices_error']),
      missedCalls: _int(j['missed_calls']) ?? 0,
    );
  }
}

/// Appareil vu par la Freebox (lecture `freebox_devices`).
class LanDevice {
  const LanDevice({required this.name, required this.vendor, required this.ip, required this.active});
  final String name;
  final String vendor;
  final String ip;
  final bool active;

  static List<LanDevice> list(Object? value) => [
        for (final d in _list(value).map(_map))
          LanDevice(name: _str(d['name']) ?? '', vendor: _str(d['vendor']) ?? '', ip: _str(d['ip']) ?? '', active: _bool(d['active']) ?? false),
      ];
}
