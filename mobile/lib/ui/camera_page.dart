/// Une caméra en plein écran : fluide ou HD, orientation (maintenir pour tourner), positions
/// enregistrées, son, capture partageable.
library;

import 'dart:async';
import 'dart:io';

import 'package:material_ui/material_ui.dart';
import 'package:path_provider/path_provider.dart';
import 'package:share_plus/share_plus.dart';

import '../api/client.dart';
import '../api/models.dart';
import '../api/protocol.dart';
import '../audio/pcm_player.dart';
import 'camera_image.dart';
import 'common.dart';
import 'recordings_page.dart';
import 'theme.dart';

class CameraPage extends StatefulWidget {
  const CameraPage({super.key, required this.client, required this.cameraId});
  final HomeSmartClient client;
  final String cameraId;

  @override
  State<CameraPage> createState() => _CameraPageState();
}

class _CameraPageState extends State<CameraPage> {
  Quality _quality = Quality.sub;
  bool _sound = false;
  bool _snapping = false;

  /// Page des enregistrements ouverte par-dessus : le direct s'arrête.
  bool _away = false;
  final PcmPlayer _player = PcmPlayer();
  StreamSubscription<AudioChunk>? _audio;

  HomeSmartClient get client => widget.client;

  CameraInfo? get camera => client.cameras.where((c) => c.id == widget.cameraId).firstOrNull;

  @override
  void initState() {
    super.initState();
    client.addListener(_changed);
  }

  void _changed() {
    if (mounted) {
      setState(() {});
    }
  }

  void _watch(BuildContext context) {
    final px = (MediaQuery.sizeOf(context).longestSide * MediaQuery.devicePixelRatioOf(context)).clamp(640, 1920).round();
    client.setWatch('full', _away ? const [] : [WatchCam(widget.cameraId, maxWidth: px, want: _quality)]);
  }

  @override
  void dispose() {
    client.removeListener(_changed);
    client.setWatch('full', const []);
    if (_sound) {
      unawaited(client.listen(widget.cameraId, false).catchError((_) {}));
    }
    unawaited(_audio?.cancel());
    unawaited(_player.stop());
    super.dispose();
  }

  bool _allowed() {
    if (client.can(Perm.cameras)) {
      return true;
    }
    toast(context, 'Ton compte ne peut pas piloter les caméras');
    return false;
  }

  Future<void> _toggleSound() async {
    if (!_allowed()) {
      return;
    }
    final on = !_sound;
    try {
      await client.listen(widget.cameraId, on);
    } on CallError catch (e) {
      if (mounted) {
        toast(context, e.message);
      }
      return;
    }
    if (on) {
      _audio = client.audio.where((a) => a.cam == widget.cameraId && !a.playback).listen((a) async {
        final ok = await _player.play(a.rate, a.pcm);
        if (!ok && !_player.available && mounted && _sound) {
          toast(context, 'Pas de sortie son sur cet appareil');
          await _toggleSound();
        }
      });
    } else {
      await _audio?.cancel();
      _audio = null;
      await _player.stop();
    }
    if (mounted) {
      setState(() => _sound = on);
    }
  }

  Future<void> _openRecordings() async {
    if (_sound) {
      await _toggleSound();
    }
    if (!mounted) {
      return;
    }
    setState(() => _away = true);
    await Navigator.push(context, MaterialPageRoute<void>(builder: (_) => RecordingsPage(client: client, cameraId: widget.cameraId)));
    if (mounted) {
      setState(() => _away = false);
    }
  }

  Future<void> _snapshot() async {
    if (!_allowed() || _snapping) {
      return;
    }
    setState(() => _snapping = true);
    try {
      final dir = Directory('${(await getTemporaryDirectory()).path}${Platform.pathSeparator}captures');
      final file = await client.snapshot(widget.cameraId, dir);
      if (!mounted) {
        return;
      }
      toast(context, 'Capture enregistrée');
      if (Platform.isAndroid || Platform.isIOS) {
        await SharePlus.instance.share(ShareParams(files: [XFile(file.path)], text: camera?.name));
      }
    } on CallError catch (e) {
      if (mounted) {
        toast(context, e.message);
      }
    } finally {
      if (mounted) {
        setState(() => _snapping = false);
      }
    }
  }

  Future<void> _run(Future<void> Function() f) async {
    if (!_allowed()) {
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

  @override
  Widget build(BuildContext context) {
    final c = camera;
    if (c == null) {
      return Scaffold(appBar: AppBar(), body: const Center(child: Text('Caméra retirée du serveur', style: TextStyle(color: Palette.muted))));
    }
    _watch(context);
    return Scaffold(
      appBar: AppBar(title: Text(c.name), actions: [
        TextButton.icon(key: const Key('recordings'), onPressed: _openRecordings, icon: const Icon(Icons.video_library_rounded), label: const Text('Enregistrements')),
      ]),
      body: SafeArea(
        child: ListView(padding: EdgeInsets.zero, children: [
          AspectRatio(
            aspectRatio: 16 / 9,
            child: InteractiveViewer(maxScale: 5, child: CameraImage(client: client, camera: c, fit: BoxFit.contain)),
          ),
          Padding(
            padding: const EdgeInsets.fromLTRB(16, 14, 16, 8),
            child: Row(children: [
              SegmentedButton<Quality>(
                segments: [
                  const ButtonSegment(value: Quality.sub, label: Text('Fluide')),
                  ButtonSegment(value: Quality.main, label: const Text('HD'), enabled: !c.mainUnavailable),
                ],
                selected: {_quality},
                onSelectionChanged: (s) => setState(() => _quality = s.first),
              ),
              const Spacer(),
              IconButton.filledTonal(
                key: const Key('sound'),
                tooltip: _sound ? 'Couper le son' : 'Écouter',
                onPressed: _toggleSound,
                icon: Icon(_sound ? Icons.volume_up_rounded : Icons.volume_off_rounded, color: _sound ? Palette.accent : null),
              ),
              const SizedBox(width: 8),
              IconButton.filledTonal(
                key: const Key('snapshot'),
                tooltip: 'Capture',
                onPressed: _snapping ? null : _snapshot,
                icon: _snapping
                    ? const SizedBox(width: 18, height: 18, child: CircularProgressIndicator(strokeWidth: 2))
                    : const Icon(Icons.photo_camera_rounded),
              ),
            ]),
          ),
          if (c.notice != null) Padding(padding: const EdgeInsets.symmetric(horizontal: 16), child: Text(c.notice!, style: const TextStyle(color: Palette.muted, fontSize: 13))),
          if (c.ptz == true) _ptz(c),
          if (c.presets.isNotEmpty || c.homeSupported == true) _presets(c),
        ]),
      ),
    );
  }

  Widget _ptz(CameraInfo c) {
    Widget arrow(IconData icon, double pan, double tilt, String label) => GestureDetector(
          onTapDown: (_) => _run(() => client.cameraMove(c.id, pan, tilt)),
          onTapUp: (_) => _run(() => client.cameraStop(c.id)),
          onTapCancel: () => _run(() => client.cameraStop(c.id)),
          child: Tooltip(
            message: label,
            child: Container(
              width: 64,
              height: 64,
              decoration: BoxDecoration(color: Palette.raised, borderRadius: BorderRadius.circular(16)),
              child: Icon(icon, size: 32),
            ),
          ),
        );
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 12),
      child: Column(children: [
        const Text('Maintiens une flèche pour tourner', style: TextStyle(color: Palette.faint, fontSize: 12)),
        const SizedBox(height: 10),
        arrow(Icons.keyboard_arrow_up_rounded, 0, 0.5, 'Haut'),
        const SizedBox(height: 8),
        Row(mainAxisAlignment: MainAxisAlignment.center, children: [
          arrow(Icons.keyboard_arrow_left_rounded, -0.5, 0, 'Gauche'),
          const SizedBox(width: 8),
          SizedBox(
            width: 64,
            height: 64,
            child: c.homeSupported == true
                ? IconButton(tooltip: 'Position d\'origine', onPressed: () => _run(() => client.cameraHome(c.id)), icon: const Icon(Icons.home_rounded))
                : null,
          ),
          const SizedBox(width: 8),
          arrow(Icons.keyboard_arrow_right_rounded, 0.5, 0, 'Droite'),
        ]),
        const SizedBox(height: 8),
        arrow(Icons.keyboard_arrow_down_rounded, 0, -0.5, 'Bas'),
      ]),
    );
  }

  Widget _presets(CameraInfo c) => Padding(
        padding: const EdgeInsets.fromLTRB(16, 4, 16, 16),
        child: Wrap(spacing: 8, runSpacing: 8, children: [
          for (final p in c.presets)
            ActionChip(
              avatar: const Icon(Icons.place_rounded, size: 16),
              label: Text(p.name.isEmpty ? p.token : p.name),
              onPressed: () => _run(() => client.cameraGotoPreset(c.id, p.token)),
            ),
        ]),
      );
}
