/// Image en direct d'une caméra : JPEG décodé, réception accusée une fois l'image prête (le
/// serveur n'envoie la suivante qu'à ce moment : le débit suit ce que le téléphone affiche).
library;

import 'dart:async';
import 'dart:typed_data';
import 'dart:ui' as ui;

import 'package:material_ui/material_ui.dart';

import '../api/client.dart';
import '../api/models.dart';
import '../api/protocol.dart';
import 'theme.dart';

class CameraImage extends StatefulWidget {
  const CameraImage({super.key, required this.client, required this.camera, this.fit = BoxFit.cover, this.playback = false});
  final HomeSmartClient client;
  final CameraInfo camera;
  final BoxFit fit;

  /// La relecture d'un enregistrement au lieu du direct.
  final bool playback;

  @override
  State<CameraImage> createState() => _CameraImageState();
}

class _CameraImageState extends State<CameraImage> {
  StreamSubscription<CameraFrame>? _sub;
  ui.Image? _image;
  Uint8List? _next;
  bool _decoding = false;
  DateTime? _lastFrame;

  @override
  void initState() {
    super.initState();
    _subscribe();
  }

  @override
  void didUpdateWidget(CameraImage old) {
    super.didUpdateWidget(old);
    if (old.camera.id != widget.camera.id || old.client != widget.client) {
      unawaited(_sub?.cancel());
      _image?.dispose();
      _image = null;
      _subscribe();
    }
  }

  void _subscribe() {
    final id = widget.camera.id;
    _sub = widget.client.frames.where((f) => f.cam == id && f.playback == widget.playback).listen((f) {
      _next = f.jpeg;
      unawaited(_decode());
    });
  }

  Future<void> _decode() async {
    if (_decoding) {
      return;
    }
    _decoding = true;
    try {
      while (_next != null && mounted) {
        final bytes = _next!;
        _next = null;
        try {
          final codec = await ui.instantiateImageCodec(bytes);
          final frame = await codec.getNextFrame();
          codec.dispose();
          if (!mounted) {
            frame.image.dispose();
            return;
          }
          final old = _image;
          setState(() {
            _image = frame.image;
            _lastFrame = DateTime.now();
          });
          old?.dispose();
        } catch (_) {
          // Image abîmée : on attend la suivante.
        }
        widget.client.ackFrame(widget.camera.id, playback: widget.playback);
      }
    } finally {
      _decoding = false;
    }
  }

  @override
  void dispose() {
    unawaited(_sub?.cancel());
    _image?.dispose();
    super.dispose();
  }

  String _status() {
    if (widget.playback) {
      return 'Chargement de la séquence…';
    }
    final c = widget.camera;
    if (c.online == false) {
      return c.error ?? 'Caméra hors ligne';
    }
    if (c.waitingRetry) {
      return 'Nouvel essai bientôt…';
    }
    return c.error ?? 'Connexion au flux…';
  }

  @override
  Widget build(BuildContext context) {
    final img = _image;
    // Image figée depuis 5 s : flux interrompu.
    final stale = !widget.playback && _lastFrame != null && DateTime.now().difference(_lastFrame!) > const Duration(seconds: 5);
    return Stack(fit: StackFit.expand, children: [
      const ColoredBox(color: Colors.black),
      if (img != null) RawImage(image: img, fit: widget.fit, filterQuality: FilterQuality.medium),
      if (img == null)
        Center(
          child: Padding(
            padding: const EdgeInsets.all(16),
            child: Column(mainAxisSize: MainAxisSize.min, children: [
              if (widget.playback || widget.camera.online != false) const SizedBox(width: 22, height: 22, child: CircularProgressIndicator(strokeWidth: 2)),
              if (!widget.playback && widget.camera.online == false) const Icon(Icons.videocam_off_rounded, color: Palette.faint),
              const SizedBox(height: 10),
              Text(_status(), textAlign: TextAlign.center, style: const TextStyle(color: Palette.muted, fontSize: 13)),
            ]),
          ),
        ),
      if (img != null && stale)
        const Positioned(
          right: 8,
          top: 8,
          child: Icon(Icons.pause_circle_filled_rounded, color: Palette.warn, size: 20),
        ),
      // En haut à droite, comme sur le bureau : la date de la caméra est souvent à gauche.
      if (!widget.playback && widget.camera.rec.recording)
        Positioned(
          right: stale ? 36 : 8,
          top: 8,
          child: Container(
            padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 3),
            decoration: BoxDecoration(color: Colors.black54, borderRadius: BorderRadius.circular(10)),
            child: const Row(mainAxisSize: MainAxisSize.min, children: [
              Icon(Icons.circle, size: 8, color: Palette.crit),
              SizedBox(width: 5),
              Text('REC', style: TextStyle(fontSize: 11, fontWeight: FontWeight.w700)),
            ]),
          ),
        ),
    ]);
  }
}
