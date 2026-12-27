/// Enregistrements vidéo gardés par HomeSmart (réponses de `src/hub/cameras/record.rs`).
library;

String? _str(Object? v) => v is String && v.isNotEmpty ? v : null;
int _int(Object? v) => v is num ? v.toInt() : 0;
Map<String, Object?> _map(Object? v) => v is Map ? v.cast<String, Object?>() : const {};
DateTime? _date(Object? v) => v is String ? DateTime.tryParse(v)?.toLocal() : null;

enum RecordMode {
  off('Non'),
  continuous('En continu'),
  event('Sur événement');

  const RecordMode(this.label);
  final String label;
}

/// Réglages et état de l'enregistrement d'une caméra (`RecordView`).
class RecordInfo {
  const RecordInfo({this.mode = RecordMode.off, this.state = 'off', this.error, this.config = const {}});

  final RecordMode mode;

  /// `off`, `connecting`, `watching`, `recording` ou `failing`.
  final String state;
  final String? error;

  /// Réglages tels que le serveur les a donnés : renvoyés en entier, une valeur changée.
  final Map<String, Object?> config;

  bool get recording => state == 'recording';
  bool get failing => state == 'failing';
  bool get hd => config['quality'] != 'sub';
  bool get audio => config['audio'] != false;

  Map<String, Object?> withValue(String key, Object? value) => {...config, key: value};

  factory RecordInfo.fromJson(Object? v) {
    final j = _map(v), c = _map(j['config']);
    return RecordInfo(
      mode: RecordMode.values.firstWhere((m) => m.name == c['mode'], orElse: () => RecordMode.off),
      state: _str(j['state']) ?? 'off',
      error: _str(j['error']),
      config: c,
    );
  }
}

/// Place réservée, commune à toutes les caméras (`RecordingView`).
class RecordingInfo {
  const RecordingInfo({required this.settings, required this.folder, required this.used, required this.free, required this.days, required this.perCamera, this.error});

  final Map<String, Object?> settings;
  final String folder;
  final int used;
  final int free;

  /// Jours gardés au rythme actuel.
  final double? days;

  /// Octets et dossier, par identifiant de caméra.
  final Map<String, (int, String)> perCamera;
  final String? error;

  int get limitGb => _int(settings['limit_gb']);

  factory RecordingInfo.fromJson(Object? v) {
    final j = _map(v);
    final days = j['days'];
    return RecordingInfo(
      settings: _map(j['settings']),
      folder: _str(j['folder']) ?? '',
      used: _int(j['used']),
      free: _int(j['free']),
      days: days is num ? days.toDouble() : null,
      error: _str(j['error']),
      perCamera: {
        for (final c in (j['cameras'] is List ? j['cameras']! as List : const []).map(_map))
          ?_str(c['camera']): (_int(c['bytes']), _str(c['folder']) ?? ''),
      },
    );
  }

  /// « 12,4 Go sur 20 Go, de quoi garder environ 6 jours ».
  String get summary {
    final d = days;
    final lasting = d == null ? '' : ', de quoi garder environ ${d >= 2 ? '${d.round()} jours' : '${(d * 24).round().clamp(1, 48)} h'}';
    return '${bytes(used)} sur $limitGb Go$lasting';
  }
}

/// « 850 Ko », « 12 Mo », « 3,4 Go ».
String bytes(int b) {
  if (b >= 1000000000) {
    return '${(b / 1e9).toStringAsFixed(1).replaceAll('.', ',')} Go';
  }
  return b >= 1000000 ? '${(b / 1e6).round()} Mo' : '${(b / 1e3).round()} Ko';
}

/// Une séquence enregistrée.
class Clip {
  const Clip(this.start, this.end);
  final DateTime start;
  final DateTime end;

  int get secs => end.difference(start).inSeconds;
  bool contains(DateTime t) => !t.isBefore(start) && t.isBefore(end);

  /// Séquences d'une journée (`DayFootage`), dans l'ordre.
  static List<Clip> listOf(Object? v) {
    final clips = _map(v)['clips'];
    return [
      for (final c in (clips is List ? clips : const []).map(_map))
        if ((_date(c['start']), _date(c['end'])) case (final a?, final b?)) Clip(a, b),
    ];
  }
}

/// Relecture et export en cours (`PlaybackView`).
class PlaybackInfo {
  const PlaybackInfo({this.active = false, this.playing = false, this.paused = false, this.ended = false, this.hasSound, this.position, this.error, this.exporting = false, this.exportProgress = 0, this.exportDone, this.exportError});

  final bool active;
  final bool playing;
  final bool paused;
  final bool ended;
  final bool? hasSound;
  final DateTime? position;
  final String? error;
  final bool exporting;
  final double exportProgress;

  /// Fichier exporté, sur le serveur.
  final String? exportDone;
  final String? exportError;

  factory PlaybackInfo.fromJson(Object? v) {
    final j = _map(v);
    final p = j['export_progress'], s = j['sound'];
    return PlaybackInfo(
      active: j['active'] == true,
      playing: j['playing'] == true,
      paused: j['paused'] == true,
      ended: j['ended'] == true,
      hasSound: s is bool ? s : null,
      position: _date(j['position']),
      error: _str(j['error']),
      exporting: j['exporting'] == true,
      exportProgress: p is num ? p.toDouble() : 0,
      exportDone: _str(j['export_done']),
      exportError: _str(j['export_error']),
    );
  }
}
