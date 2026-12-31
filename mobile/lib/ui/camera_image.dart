/// Image en direct d'une caméra. Chaque image reçue n'est décodée qu'une fois, même montrée à
/// plusieurs endroits ; la réception est accusée une fois l'image prête (le serveur n'envoie la
/// suivante qu'à ce moment : le débit suit ce que le téléphone affiche).
library;

import 'dart:async';
import 'dart:typed_data';
import 'dart:ui' as ui;

import 'package:material_ui/material_ui.dart';

import '../api/client.dart';
import '../api/models.dart';
import '../api/protocol.dart';
import '../platform/platform.dart';
import 'theme.dart';

/// Dernière image d'une caméra, partagée par la grille et la page de la caméra : ouvrir une caméra
/// montre tout de suite l'image de sa vignette, et y revenir aussi. Le flux n'est décodé que si
/// quelqu'un regarde.
class CameraFeed extends ChangeNotifier {
  CameraFeed._(this.client, this.cam, this.playback);

  static final _all = Expando<Map<(String, bool), CameraFeed>>();

  static CameraFeed of(HomeSmartClient client, String cam, {bool playback = false}) => (_all[client] ??= {}).putIfAbsent((cam, playback), () => CameraFeed._(client, cam, playback));

  /// Session fermée : plus aucune image de la maison ne reste en mémoire.
  static void forget(HomeSmartClient client) {
    for (final f in _all[client]?.values ?? const <CameraFeed>[]) {
      f._drop();
    }
  }

  final HomeSmartClient client;
  final String cam;
  final bool playback;

  ui.Image? image;
  DateTime? at;

  StreamSubscription<CameraFrame>? _sub;
  Uint8List? _next;
  bool _decoding = false;

  @override
  void addListener(VoidCallback listener) {
    super.addListener(listener);
    _sub ??= client.frames.where((f) => f.cam == cam && f.playback == playback).listen((f) {
      _next = f.jpeg;
      unawaited(_decode());
    });
  }

  @override
  void removeListener(VoidCallback listener) {
    super.removeListener(listener);
    if (!hasListeners) {
      unawaited(_sub?.cancel());
      _sub = null;
      _next = null;
      if (playback) {
        // Une autre séquence ne doit pas commencer par l'image de la précédente.
        _drop();
      }
    }
  }

  void _drop() {
    image?.dispose();
    image = null;
    at = null;
  }

  Future<void> _decode() async {
    if (_decoding) {
      return;
    }
    _decoding = true;
    try {
      while (_next != null) {
        final bytes = _next!;
        _next = null;
        try {
          final fresh = await decodeJpeg(bytes);
          if (_sub == null) {
            fresh.dispose();
            return;
          }
          image?.dispose();
          image = fresh;
          at = DateTime.now();
          notifyListeners();
        } catch (_) {
          // Image abîmée : on attend la suivante.
        }
        client.ackFrame(cam, playback: playback);
      }
    } finally {
      _decoding = false;
    }
  }
}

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
  late CameraFeed _feed = CameraFeed.of(widget.client, widget.camera.id, playback: widget.playback);

  /// Regardée depuis (l'onglet peut être caché).
  DateTime _since = DateTime.now();
  Timer? _clock;

  /// Aucune image nouvelle depuis un moment : l'attente se montre.
  bool _waiting = false;

  @override
  void initState() {
    super.initState();
    _feed.addListener(_fresh);
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    final visible = TickerMode.valuesOf(context).enabled;
    if (visible && _clock == null) {
      _since = DateTime.now();
      _waiting = false;
      _clock = Timer.periodic(const Duration(seconds: 1), (_) => _check());
    } else if (!visible) {
      _clock?.cancel();
      _clock = null;
    }
  }

  @override
  void didUpdateWidget(CameraImage old) {
    super.didUpdateWidget(old);
    if (old.camera.id != widget.camera.id || old.client != widget.client || old.playback != widget.playback) {
      _feed.removeListener(_fresh);
      _feed = CameraFeed.of(widget.client, widget.camera.id, playback: widget.playback)..addListener(_fresh);
      _since = DateTime.now();
      _waiting = false;
      _shown = _feed.image != null;
    }
  }

  @override
  void dispose() {
    _clock?.cancel();
    _feed.removeListener(_fresh);
    super.dispose();
  }

  /// Une image est là (sinon l'attente la remplace).
  late bool _shown = _feed.image != null;

  void _fresh() {
    final shown = _feed.image != null;
    if (_waiting || shown != _shown) {
      setState(() {
        _waiting = false;
        _shown = shown;
      });
    }
  }

  /// Direct figé depuis 5 s, ou image gardée d'avant que le direct ne remplace toujours pas.
  void _check() {
    final (at, now) = (_feed.at, DateTime.now());
    final late = !widget.playback && at != null && now.difference(at).inSeconds >= 5 && now.difference(_since).inMilliseconds > 2500;
    if (late != _waiting && mounted) {
      setState(() => _waiting = late);
    }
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
    final offline = !widget.playback && widget.camera.online == false;
    // `Material` : le texte garde son style pendant que l'image grandit de la grille à sa page.
    return Material(type: MaterialType.transparency, child: Stack(fit: StackFit.expand, children: [
      // Une nouvelle image ne fait que repeindre cette zone : rien n'est reconstruit autour.
      ColoredBox(color: Colors.black, child: RepaintBoundary(child: CustomPaint(painter: _FramePainter(_feed, widget.fit), size: Size.infinite))),
      AnimatedSwitcher(
        duration: const Duration(milliseconds: 220),
        layoutBuilder: (current, previous) => Stack(fit: StackFit.expand, children: [...previous, ?current]),
        child: _shown
            ? const SizedBox.shrink()
            : ColoredBox(
                color: Colors.black,
                child: Center(
                  child: Padding(
                    padding: const EdgeInsets.all(16),
                    child: Column(mainAxisSize: MainAxisSize.min, children: [
                      if (offline) const Icon(Icons.videocam_off_rounded, color: Palette.faint) else const SizedBox(width: 22, height: 22, child: CircularProgressIndicator(strokeWidth: 2)),
                      const SizedBox(height: 10),
                      Text(_status(), textAlign: TextAlign.center, style: const TextStyle(color: Palette.muted, fontSize: 13)),
                    ]),
                  ),
                ),
              ),
      ),
      // En haut à droite, comme sur le bureau : la date de la caméra est souvent à gauche.
      Positioned(
        right: 10,
        top: 10,
        child: Row(mainAxisSize: MainAxisSize.min, children: [
          if (_waiting) _Badge(offline ? 'Hors ligne' : 'Image figée', color: Palette.warn),
          if (!widget.playback && widget.camera.rec.recording) const Padding(padding: EdgeInsets.only(left: 6), child: _Badge('REC', color: Palette.crit)),
        ]),
      ),
    ]));
  }
}

/// Peint la dernière image du flux ; se repeint à chaque nouvelle.
class _FramePainter extends CustomPainter {
  _FramePainter(this.feed, this.fit) : super(repaint: feed);
  final CameraFeed feed;
  final BoxFit fit;

  @override
  void paint(Canvas canvas, Size size) {
    final img = feed.image;
    if (img == null || size.isEmpty) {
      return;
    }
    final whole = Size(img.width.toDouble(), img.height.toDouble());
    final fitted = applyBoxFit(fit, whole, size);
    final from = Alignment.center.inscribe(fitted.source, Offset.zero & whole);
    final to = Alignment.center.inscribe(fitted.destination, Offset.zero & size);
    // « medium » fabrique des réductions de chaque image : utile seulement si on la réduit beaucoup.
    final quality = from.width > to.width * 3 ? FilterQuality.medium : FilterQuality.low;
    canvas.drawImageRect(img, from, to, Paint()..filterQuality = quality);
  }

  @override
  bool shouldRepaint(_FramePainter old) => old.feed != feed || old.fit != fit;
}

class _Badge extends StatelessWidget {
  const _Badge(this.text, {required this.color});
  final String text;
  final Color color;

  @override
  Widget build(BuildContext context) => Container(
        padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 3),
        decoration: BoxDecoration(color: const Color(0x99000000), borderRadius: BorderRadius.circular(10)),
        child: Row(mainAxisSize: MainAxisSize.min, children: [
          Icon(Icons.circle, size: 8, color: color),
          const SizedBox(width: 5),
          Text(text, style: const TextStyle(fontSize: 11, fontWeight: FontWeight.w700)),
        ]),
      );
}
