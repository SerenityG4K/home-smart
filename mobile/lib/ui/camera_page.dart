/// Une caméra : fluide ou HD, orientation (maintenir pour tourner), positions enregistrées, son,
/// capture partageable. Téléphone couché : l'image prend tout l'écran.
library;

import 'dart:async';

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../api/client.dart';
import '../api/models.dart';
import '../api/protocol.dart';
import '../platform/platform.dart';
import 'camera_image.dart';
import 'common.dart';
import 'recordings_page.dart';
import 'theme.dart';
import 'watch.dart';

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

  void _watch(BuildContext context) {
    final px = (MediaQuery.sizeOf(context).longestSide * MediaQuery.devicePixelRatioOf(context)).clamp(640, 1920).round();
    client.setWatch('full', _away ? const [] : [WatchCam(widget.cameraId, maxWidth: px, want: _quality)]);
  }

  @override
  void dispose() {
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
    if (on) {
      _player.prepare();
    }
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
      final file = await client.snapshot(widget.cameraId);
      if (!mounted) {
        return;
      }
      toast(context, 'Capture enregistrée');
      await file.offer(camera?.name);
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
  Widget build(BuildContext context) => Watch(client, select: () => client.cameras, builder: (context, _) => _page(context));

  Widget _page(BuildContext context) {
    final c = camera;
    if (c == null) {
      return Scaffold(appBar: AppBar(), body: const Center(child: Text('Caméra retirée du serveur', style: TextStyle(color: Palette.muted))));
    }
    _watch(context);
    final size = MediaQuery.sizeOf(context);
    final image = InteractiveViewer(maxScale: 5, child: Hero(tag: 'camera-${c.id}', child: CameraImage(client: client, camera: c, fit: BoxFit.contain)));
    if (size.width > size.height && size.height < 520) {
      return Scaffold(
        backgroundColor: Colors.black,
        body: Stack(fit: StackFit.expand, children: [
          image,
          SafeArea(
            minimum: const EdgeInsets.all(12),
            child: Column(mainAxisAlignment: MainAxisAlignment.spaceBetween, children: [
              Align(
                alignment: Alignment.topLeft,
                child: IconButton.filled(style: _over, tooltip: 'Retour', onPressed: () => Navigator.maybePop(context), icon: const Icon(Icons.arrow_back_rounded)),
              ),
              Align(alignment: Alignment.bottomRight, child: Column(mainAxisSize: MainAxisSize.min, children: _actions(_over))),
            ]),
          ),
        ]),
      );
    }
    return Scaffold(
      appBar: AppBar(title: Text(c.name), actions: [
        TextButton.icon(key: const Key('recordings'), onPressed: _openRecordings, icon: const Icon(Icons.video_library_rounded, size: 20), label: const Text('Enregistrements')),
        const SizedBox(width: 6),
      ]),
      body: SafeArea(
        child: Center(
          child: ConstrainedBox(
            constraints: const BoxConstraints(maxWidth: 980),
            child: ListView(children: [
              ClipRRect(
                borderRadius: BorderRadius.circular(size.width > 980 ? 22 : 0),
                child: AspectRatio(aspectRatio: 16 / 9, child: image),
              ),
              Padding(
                padding: const EdgeInsets.fromLTRB(16, 16, 16, 8),
                child: Row(children: [
                  SegmentedButton<Quality>(
                    showSelectedIcon: false,
                    segments: [
                      const ButtonSegment(value: Quality.sub, label: Text('Fluide')),
                      ButtonSegment(value: Quality.main, label: const Text('HD'), enabled: !c.mainUnavailable),
                    ],
                    selected: {_quality},
                    onSelectionChanged: (s) => setState(() => _quality = s.first),
                  ),
                  const Spacer(),
                  ..._actions(IconButton.styleFrom(backgroundColor: Palette.raised, foregroundColor: Palette.text, fixedSize: const Size(46, 46))),
                ]),
              ),
              if (c.notice != null) Padding(padding: const EdgeInsets.symmetric(horizontal: 16), child: Text(c.notice!, style: const TextStyle(color: Palette.muted, fontSize: 13))),
              if (c.ptz == true)
                Padding(
                  padding: const EdgeInsets.symmetric(vertical: 22),
                  child: Center(
                    child: _MovePad(
                      onMove: (pan, tilt) => _run(() => client.cameraMove(c.id, pan, tilt)),
                      onStop: () => _run(() => client.cameraStop(c.id)),
                      onHome: c.homeSupported == true ? () => _run(() => client.cameraHome(c.id)) : null,
                    ),
                  ),
                ),
              if (c.presets.isNotEmpty) _presets(c),
            ]),
          ),
        ),
      ),
    );
  }

  /// Boutons posés sur l'image.
  static final _over = IconButton.styleFrom(backgroundColor: const Color(0x99000000), foregroundColor: Palette.text, fixedSize: const Size(46, 46));

  List<Widget> _actions(ButtonStyle style) => [
        IconButton.filled(
          key: const Key('sound'),
          tooltip: _sound ? 'Couper le son' : 'Écouter',
          style: _sound ? IconButton.styleFrom(backgroundColor: Palette.accent, foregroundColor: Palette.onAccent, fixedSize: const Size(46, 46)) : style,
          onPressed: _toggleSound,
          icon: Icon(_sound ? Icons.volume_up_rounded : Icons.volume_off_rounded),
        ),
        const SizedBox.square(dimension: 10),
        IconButton.filled(
          key: const Key('snapshot'),
          tooltip: 'Capture',
          style: style,
          onPressed: _snapping ? null : _snapshot,
          icon: _snapping ? const SizedBox(width: 18, height: 18, child: CircularProgressIndicator(strokeWidth: 2)) : const Icon(Icons.photo_camera_rounded),
        ),
      ];

  Widget _presets(CameraInfo c) => Padding(
        padding: const EdgeInsets.fromLTRB(16, 0, 16, 20),
        child: Wrap(alignment: WrapAlignment.center, spacing: 8, runSpacing: 8, children: [
          for (final p in c.presets)
            ActionChip(
              avatar: const Icon(Icons.place_rounded, size: 16, color: Palette.accent),
              label: Text(p.name.isEmpty ? p.token : p.name),
              onPressed: () => _run(() => client.cameraGotoPreset(c.id, p.token)),
            ),
        ]),
      );
}

/// Pavé d'orientation : un disque, une flèche par côté. Tourne tant qu'une flèche est tenue.
class _MovePad extends StatefulWidget {
  const _MovePad({required this.onMove, required this.onStop, this.onHome});
  final void Function(double pan, double tilt) onMove;
  final VoidCallback onStop;

  /// Position d'origine, si la caméra la connaît.
  final VoidCallback? onHome;

  @override
  State<_MovePad> createState() => _MovePadState();
}

class _MovePadState extends State<_MovePad> {
  String? _held;

  void _hold(String? side) => setState(() => _held = side);

  /// Téléphone tourné ou page quittée, le doigt encore sur une flèche : la caméra ne doit pas
  /// continuer seule.
  @override
  void dispose() {
    if (_held != null) {
      widget.onStop();
    }
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    Widget arrow(Alignment at, IconData icon, double pan, double tilt, String label) => Align(
          alignment: at,
          child: Semantics(
            button: true,
            label: 'Tourner : ${label.toLowerCase()}',
            child: GestureDetector(
              behavior: HitTestBehavior.opaque,
              onTapDown: (_) {
                _hold(label);
                unawaited(HapticFeedback.selectionClick());
                widget.onMove(pan, tilt);
              },
              onTapUp: (_) {
                _hold(null);
                widget.onStop();
              },
              onTapCancel: () {
                if (_held == label) {
                  _hold(null);
                  widget.onStop();
                }
              },
              child: SizedBox.square(
                dimension: 72,
                child: Center(
                  child: AnimatedContainer(
                    duration: const Duration(milliseconds: 120),
                    width: 54,
                    height: 54,
                    decoration: BoxDecoration(shape: BoxShape.circle, color: _held == label ? Palette.accent.withValues(alpha: 0.24) : Colors.transparent),
                    child: Icon(icon, size: 34, color: _held == label ? Palette.accent : Palette.text),
                  ),
                ),
              ),
            ),
          ),
        );
    return Container(
      width: 216,
      height: 216,
      decoration: BoxDecoration(shape: BoxShape.circle, color: Palette.surface, border: Border.all(color: Palette.line)),
      child: Stack(children: [
        arrow(Alignment.topCenter, Icons.keyboard_arrow_up_rounded, 0, 0.5, 'Haut'),
        arrow(Alignment.centerLeft, Icons.keyboard_arrow_left_rounded, -0.5, 0, 'Gauche'),
        arrow(Alignment.centerRight, Icons.keyboard_arrow_right_rounded, 0.5, 0, 'Droite'),
        arrow(Alignment.bottomCenter, Icons.keyboard_arrow_down_rounded, 0, -0.5, 'Bas'),
        Center(
          child: widget.onHome == null
              ? const SizedBox.square(dimension: 10, child: DecoratedBox(decoration: BoxDecoration(shape: BoxShape.circle, color: Palette.raisedHi)))
              : IconButton.filled(
                  style: IconButton.styleFrom(backgroundColor: Palette.raised, foregroundColor: Palette.text, fixedSize: const Size(56, 56)),
                  tooltip: 'Position d\'origine',
                  onPressed: widget.onHome,
                  icon: const Icon(Icons.home_rounded),
                ),
        ),
      ]),
    );
  }
}
