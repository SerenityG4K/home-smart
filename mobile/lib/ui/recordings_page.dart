/// Enregistrements d'une caméra gardés par HomeSmart : jours, image relue, frise, séquences, export.
library;

import 'dart:async';
import 'dart:io';
import 'dart:typed_data';

import 'package:material_ui/material_ui.dart';
import 'package:path_provider/path_provider.dart';
import 'package:share_plus/share_plus.dart';

import '../api/client.dart';
import '../api/models.dart';
import '../api/protocol.dart';
import '../api/recording.dart';
import '../audio/pcm_player.dart';
import 'camera_image.dart';
import 'common.dart';
import 'record_settings.dart';
import 'theme.dart';

const _weekdays = ['lun.', 'mar.', 'mer.', 'jeu.', 'ven.', 'sam.', 'dim.'];

DateTime _day(DateTime t) => DateTime(t.year, t.month, t.day);

/// « Aujourd'hui », « Hier », « sam. 17 ».
String dayLabel(DateTime d, DateTime today) {
  final ago = DateTime.utc(today.year, today.month, today.day).difference(DateTime.utc(d.year, d.month, d.day)).inDays;
  return switch (ago) { 0 => 'Aujourd\'hui', 1 => 'Hier', _ => '${_weekdays[d.weekday - 1]} ${d.day}' };
}

String _hms(DateTime t) => '${two(t.hour)}:${two(t.minute)}:${two(t.second)}';

class RecordingsPage extends StatefulWidget {
  const RecordingsPage({super.key, required this.client, required this.cameraId});
  final HomeSmartClient client;
  final String cameraId;

  @override
  State<RecordingsPage> createState() => _RecordingsPageState();
}

class _RecordingsPageState extends State<RecordingsPage> {
  DateTime _date = _day(DateTime.now());
  List<Clip>? _clips;
  Set<DateTime> _withVideo = const {};
  RecordingInfo? _place;
  PlaybackInfo _pb = const PlaybackInfo();
  String? _error;
  Timer? _poll;
  DateTime? _listed;
  bool _reading = false;
  bool _started = false;
  bool _exporting = false;
  bool _sound = false;
  final PcmPlayer _player = PcmPlayer();
  StreamSubscription<AudioChunk>? _audio;

  /// Vignettes : une demande à la fois, la dernière ligne affichée d'abord.
  final Map<DateTime, Uint8List?> _thumbs = {};
  final List<DateTime> _wanted = [];
  bool _fetching = false;

  HomeSmartClient get client => widget.client;
  String get id => widget.cameraId;
  CameraInfo? get camera => client.cameras.where((c) => c.id == id).firstOrNull;

  @override
  void initState() {
    super.initState();
    client.addListener(_changed);
    unawaited(_load());
    unawaited(_loadDays());
    _poll = Timer.periodic(const Duration(milliseconds: 500), (_) => unawaited(_tick()));
  }

  void _changed() {
    if (mounted) {
      setState(() {});
    }
  }

  @override
  void dispose() {
    client.removeListener(_changed);
    _poll?.cancel();
    client.setWatch('playback', const []);
    if (_started) {
      unawaited(client.stopPlayback(id).catchError((_) {}));
    }
    if (_sound) {
      unawaited(client.listen(id, false, playback: true).catchError((_) {}));
    }
    unawaited(_audio?.cancel());
    unawaited(_player.stop());
    super.dispose();
  }

  Future<void> _load() async {
    final date = _date;
    _listed = DateTime.now();
    try {
      final clips = await client.recordingDay(id, date);
      if (mounted && date == _date) {
        setState(() {
          _clips = clips;
          _error = null;
        });
      }
    } on CallError catch (e) {
      if (mounted && date == _date) {
        setState(() => _error = e.message);
      }
    }
  }

  Future<void> _loadDays() async {
    final today = _day(DateTime.now());
    try {
      final days = await client.recordingDays(id, [for (var i = 0; i < 31; i++) DateTime(today.year, today.month, today.day - i)]);
      final place = await client.recording();
      if (mounted) {
        setState(() {
          _withVideo = days;
          _place = place;
        });
      }
    } on CallError {
      // Les jours restent proposés, sans leur point.
    }
  }

  Future<void> _tick() async {
    if (_reading || !client.online) {
      return;
    }
    _reading = true;
    try {
      // La journée en cours grandit.
      if (_date == _day(DateTime.now()) && DateTime.now().difference(_listed ?? DateTime(2000)).inSeconds >= 10) {
        await _load();
      }
      if (_started || _exporting) {
        final pb = await client.playback(id);
        if (mounted) {
          setState(() => _pb = pb);
        }
      }
    } on CallError {
      // Nouvel essai à la prochaine fois.
    } finally {
      _reading = false;
    }
  }

  Future<void> _run(Future<void> Function() f) async {
    if (!client.can(Perm.cameras)) {
      toast(context, 'Ton compte ne peut pas piloter les caméras');
      return;
    }
    try {
      await f();
    } on CallError catch (e) {
      if (mounted) {
        toast(context, e.message);
      }
    }
  }

  void _pick(DateTime d) {
    if (d == _date) {
      return;
    }
    if (_started) {
      unawaited(client.stopPlayback(id).catchError((_) {}));
    }
    setState(() {
      _date = d;
      _clips = null;
      _error = null;
      _started = false;
      _pb = const PlaybackInfo();
    });
    unawaited(_load());
  }

  /// Relit à partir de `at` (ou de la séquence suivante), jusqu'à la fin de la journée.
  Future<void> _playFrom(DateTime at) => _run(() async {
        final clip = (_clips ?? const <Clip>[]).where((c) => c.end.isAfter(at)).firstOrNull;
        if (clip == null) {
          toast(context, 'Aucune vidéo après ${two(at.hour)}:${two(at.minute)}');
          return;
        }
        await client.playRecording(id, at.isBefore(clip.start) ? clip.start : at, DateTime(_date.year, _date.month, _date.day + 1));
        if (mounted) {
          setState(() {
            _started = true;
            _pb = const PlaybackInfo(active: true);
          });
        }
      });

  Future<void> _toggle() async {
    if (_pb.active) {
      await _run(() => client.pausePlayback(id));
    } else if (_pb.position case final at? when !_pb.ended) {
      await _playFrom(at);
    } else if (_clips?.lastOrNull case final last?) {
      await _playFrom(last.start);
    }
  }

  Future<void> _toggleSound() => _run(() async {
        final on = !_sound;
        await client.listen(id, on, playback: true);
        if (on) {
          _audio = client.audio.where((a) => a.cam == id && a.playback).listen((a) => unawaited(_player.play(a.rate, a.pcm)));
        } else {
          await _audio?.cancel();
          await _player.stop();
        }
        if (mounted) {
          setState(() => _sound = on);
        }
      });

  /// Le serveur prépare le .mp4, qui est ensuite téléchargé puis proposé au partage.
  Future<void> _export(Clip c) => _run(() async {
        if (_exporting) {
          toast(context, 'Un export est déjà en cours');
          return;
        }
        setState(() => _exporting = true);
        try {
          await client.exportRecording(id, c.start, c.end);
          PlaybackInfo pb;
          do {
            await Future<void>.delayed(const Duration(milliseconds: 400));
            pb = await client.playback(id);
            if (!mounted) {
              return;
            }
            setState(() => _pb = pb);
          } while (pb.exporting);
          final done = pb.exportDone;
          if (done == null) {
            throw CallError(pb.exportError ?? 'Export impossible');
          }
          final dir = Directory('${(await getTemporaryDirectory()).path}${Platform.pathSeparator}exports');
          final file = await client.download(done, dir);
          if (!mounted) {
            return;
          }
          toast(context, 'Séquence exportée');
          if (Platform.isAndroid || Platform.isIOS) {
            await SharePlus.instance.share(ShareParams(files: [XFile(file.path)], text: camera?.name));
          }
        } finally {
          if (mounted) {
            setState(() => _exporting = false);
          }
        }
      });

  void _want(DateTime at) {
    if (_thumbs.containsKey(at) || _wanted.contains(at)) {
      return;
    }
    _wanted.add(at);
    if (!_fetching) {
      _fetching = true;
      unawaited(_fetchThumbs());
    }
  }

  Future<void> _fetchThumbs() async {
    while (mounted && _wanted.isNotEmpty) {
      final at = _wanted.removeLast();
      Uint8List? image;
      try {
        image = await client.recordingThumbnail(id, at.add(const Duration(seconds: 1)), 192, 108);
      } on CallError {
        image = null;
      }
      if (mounted) {
        setState(() => _thumbs[at] = image);
      }
    }
    _fetching = false;
  }

  @override
  Widget build(BuildContext context) {
    final c = camera;
    if (c == null) {
      return Scaffold(appBar: AppBar(), body: const Center(child: Text('Caméra retirée du serveur', style: TextStyle(color: Palette.muted))));
    }
    final px = (MediaQuery.sizeOf(context).longestSide * MediaQuery.devicePixelRatioOf(context)).clamp(640, 1280).round();
    client.setWatch('playback', _started ? [WatchCam(id, maxWidth: px, playback: true)] : const []);
    final clips = _clips ?? const <Clip>[];
    return Scaffold(
      appBar: AppBar(title: Text('Enregistrements · ${c.name}'), actions: [
        IconButton(
          key: const Key('record-settings'),
          tooltip: 'Régler l\'enregistrement',
          icon: const Icon(Icons.tune_rounded),
          onPressed: () async {
            await showRecordSettings(context, client, id);
            unawaited(_loadDays());
            unawaited(_load());
          },
        ),
      ]),
      body: SafeArea(
        child: Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
          AspectRatio(aspectRatio: 16 / 9, child: _screen(c, clips)),
          _transport(clips),
          Padding(
            padding: const EdgeInsets.symmetric(horizontal: 16),
            child: DayBar(date: _date, clips: clips, position: _pb.position, onSeek: (t) => unawaited(_playFrom(t))),
          ),
          const SizedBox(height: 6),
          SizedBox(height: 48, child: _days()),
          Expanded(child: _list(clips)),
        ]),
      ),
    );
  }

  Widget _screen(CameraInfo c, List<Clip> clips) {
    if (_started && _pb.error == null) {
      return Stack(fit: StackFit.expand, children: [
        InteractiveViewer(maxScale: 5, child: CameraImage(client: client, camera: c, fit: BoxFit.contain, playback: true)),
        if (_pb.position case final t?)
          Positioned(
            left: 10,
            bottom: 10,
            child: Container(
              padding: const EdgeInsets.symmetric(horizontal: 9, vertical: 4),
              decoration: BoxDecoration(color: Colors.black54, borderRadius: BorderRadius.circular(8)),
              child: Text(_hms(t), style: const TextStyle(fontWeight: FontWeight.w600)),
            ),
          ),
      ]);
    }
    final text = _pb.error ?? _error ?? (_clips == null ? 'Lecture des enregistrements…' : clips.isEmpty ? (c.rec.mode == RecordMode.off ? 'HomeSmart n\'enregistre pas cette caméra' : 'Aucune vidéo ce jour-là') : 'Choisis une séquence, ou touche la frise');
    return ColoredBox(
      color: Colors.black,
      child: Center(
        child: Padding(
          padding: const EdgeInsets.all(20),
          child: Column(mainAxisSize: MainAxisSize.min, children: [
            Text(text, textAlign: TextAlign.center, style: const TextStyle(color: Palette.muted)),
            if (_clips != null && clips.isEmpty && c.rec.mode == RecordMode.off)
              Padding(
                padding: const EdgeInsets.only(top: 12),
                child: FilledButton(onPressed: () => showRecordSettings(context, client, id), child: const Text('Régler l\'enregistrement')),
              ),
          ]),
        ),
      ),
    );
  }

  Widget _transport(List<Clip> clips) => Padding(
        padding: const EdgeInsets.fromLTRB(16, 10, 16, 10),
        child: Row(children: [
          IconButton.filled(
            key: const Key('play'),
            tooltip: _pb.active ? 'Pause' : 'Lecture',
            onPressed: clips.isEmpty ? null : _toggle,
            icon: Icon(_pb.active ? Icons.pause_rounded : Icons.play_arrow_rounded),
          ),
          const SizedBox(width: 8),
          IconButton.filledTonal(
            tooltip: _sound ? 'Couper le son' : 'Écouter',
            onPressed: clips.isEmpty || _pb.hasSound == false ? null : _toggleSound,
            icon: Icon(_sound ? Icons.volume_up_rounded : Icons.volume_off_rounded, color: _sound ? Palette.accent : null),
          ),
          const SizedBox(width: 12),
          Expanded(
            child: _exporting
                ? Column(crossAxisAlignment: CrossAxisAlignment.start, mainAxisSize: MainAxisSize.min, children: [
                    const Text('Export de la séquence…', style: TextStyle(fontSize: 13, color: Palette.muted)),
                    const SizedBox(height: 6),
                    LinearProgressIndicator(value: _pb.exporting ? _pb.exportProgress : null),
                  ])
                : Text(_place?.summary ?? '', textAlign: TextAlign.end, style: const TextStyle(fontSize: 12, color: Palette.faint)),
          ),
        ]),
      );

  Widget _days() {
    final today = _day(DateTime.now());
    return ListView.builder(
      scrollDirection: Axis.horizontal,
      reverse: true,
      padding: const EdgeInsets.symmetric(horizontal: 12),
      itemCount: 31,
      itemBuilder: (_, i) {
        final d = DateTime(today.year, today.month, today.day - i);
        return Padding(
          padding: const EdgeInsets.symmetric(horizontal: 4),
          child: ChoiceChip(
            label: Text(dayLabel(d, today)),
            avatar: _withVideo.contains(d) && d != _date ? const Icon(Icons.circle, size: 8, color: Palette.accent) : null,
            showCheckmark: false,
            selected: d == _date,
            onSelected: (_) => _pick(d),
          ),
        );
      },
    );
  }

  Widget _list(List<Clip> clips) {
    if (_clips == null && _error == null) {
      return const Waiting('Lecture des enregistrements…');
    }
    final at = _pb.position;
    return ListView.builder(
      padding: const EdgeInsets.fromLTRB(8, 4, 8, 16),
      itemCount: clips.length,
      itemBuilder: (_, i) {
        final c = clips[clips.length - 1 - i];
        final current = _started && at != null && c.contains(at);
        _want(c.start);
        final image = _thumbs[c.start];
        return ListTile(
          selected: current,
          selectedTileColor: Palette.accent.withValues(alpha: 0.12),
          shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(12)),
          contentPadding: const EdgeInsets.symmetric(horizontal: 8),
          leading: ClipRRect(
            borderRadius: BorderRadius.circular(8),
            child: SizedBox(
              width: 92,
              height: 52,
              child: image == null ? const ColoredBox(color: Palette.raised, child: Icon(Icons.movie_outlined, color: Palette.faint)) : Image.memory(image, fit: BoxFit.cover, gaplessPlayback: true),
            ),
          ),
          title: Text(_hms(c.start), style: const TextStyle(fontWeight: FontWeight.w600)),
          subtitle: Text(duration(c.secs), style: const TextStyle(color: Palette.muted)),
          trailing: IconButton(tooltip: 'Exporter et partager', icon: const Icon(Icons.ios_share_rounded), onPressed: _exporting ? null : () => _export(c)),
          onTap: () => _playFrom(c.start),
        );
      },
    );
  }
}

/// Frise de 24 h : les heures avec de la vidéo, et la tête de lecture. Toucher : relire de là.
class DayBar extends StatelessWidget {
  const DayBar({super.key, required this.date, required this.clips, this.position, required this.onSeek});
  final DateTime date;
  final List<Clip> clips;
  final DateTime? position;
  final void Function(DateTime) onSeek;

  @override
  Widget build(BuildContext context) => LayoutBuilder(
        builder: (_, box) => Semantics(
          label: 'Frise de la journée',
          child: GestureDetector(
            behavior: HitTestBehavior.opaque,
            onTapUp: (d) => onSeek(date.add(Duration(seconds: (d.localPosition.dx / box.maxWidth * 86400).round().clamp(0, 86399)))),
            child: CustomPaint(size: Size(box.maxWidth, 44), painter: _DayPainter(date, clips, position)),
          ),
        ),
      );
}

class _DayPainter extends CustomPainter {
  _DayPainter(this.date, this.clips, this.position);
  final DateTime date;
  final List<Clip> clips;
  final DateTime? position;

  @override
  void paint(Canvas canvas, Size size) {
    double x(DateTime t) => (t.difference(date).inSeconds / 86400).clamp(0, 1) * size.width;
    const h = 26.0;
    canvas.drawRRect(RRect.fromLTRBR(0, 0, size.width, h, const Radius.circular(6)), Paint()..color = Palette.raised);
    final fill = Paint()..color = Palette.accent;
    for (final c in clips) {
      final a = x(c.start), b = x(c.end);
      canvas.drawRect(Rect.fromLTRB(a, 3, b - a < 1.5 ? a + 1.5 : b, h - 3), fill);
    }
    for (var hour = 0; hour <= 24; hour += 6) {
      final p = TextPainter(text: TextSpan(text: '$hour h', style: const TextStyle(fontSize: 11, color: Palette.faint)), textDirection: TextDirection.ltr)..layout();
      p.paint(canvas, Offset((hour / 24 * size.width - p.width / 2).clamp(0, size.width - p.width), h + 3));
    }
    if (position case final t?) {
      canvas.drawRect(Rect.fromLTWH(x(t) - 1, -2, 2, h + 4), Paint()..color = Palette.text);
    }
  }

  @override
  bool shouldRepaint(_DayPainter old) => old.clips != clips || old.position != position || old.date != date;
}
