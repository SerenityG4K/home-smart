/// Grille des caméras en direct (flux léger, image réduite à la taille de la vignette). Seules les
/// caméras de l'onglet affiché sont regardées. Toucher une vignette l'agrandit jusqu'à sa page.
library;

import 'dart:async';

import 'package:material_ui/material_ui.dart';

import '../api/client.dart';
import '../api/models.dart';
import '../api/protocol.dart';
import 'camera_image.dart';
import 'camera_page.dart';
import 'common.dart';
import 'theme.dart';

class CamerasPage extends StatefulWidget {
  const CamerasPage({super.key, required this.client});
  final HomeSmartClient client;

  /// Ce que la grille montre des caméras. Leur état complet (débit, images par seconde…) change à
  /// chaque relevé : le suivre reconstruirait la page pour rien.
  static String shown(List<CameraInfo> cams) => [for (final c in cams) (c.id, c.name, c.room, c.online, c.error, c.waitingRetry, c.streaming != null, c.rec.recording)].join('\n');

  @override
  State<CamerasPage> createState() => _CamerasPageState();
}

class _CamerasPageState extends State<CamerasPage> {
  /// Grille à l'écran : ni un autre onglet, ni la page d'une caméra par-dessus. Le flux de la caméra
  /// ouverte ne s'arrête pas : sa page le regarde déjà quand la grille cesse.
  bool _visible = false;
  int _tileWidth = 640;

  HomeSmartClient get client => widget.client;

  void _watch() {
    final cams = _visible ? client.cameras : const <CameraInfo>[];
    client.setWatch('grid', [for (final c in cams) WatchCam(c.id, maxWidth: _tileWidth)]);
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _visible = TickerMode.valuesOf(context).enabled;
    _watch();
  }

  @override
  void dispose() {
    client.setWatch('grid', const []);
    super.dispose();
  }

  void _open(CameraInfo c) => unawaited(Navigator.of(context).push(MaterialPageRoute<void>(builder: (_) => CameraPage(client: client, cameraId: c.id))));

  @override
  Widget build(BuildContext context) {
    final cams = client.cameras;
    if (!client.camerasLoaded) {
      return const Waiting('Lecture des caméras…');
    }
    return LayoutBuilder(builder: (context, box) {
      final columns = box.maxWidth > 640 ? 2 : 1;
      final dpr = MediaQuery.devicePixelRatioOf(context);
      _tileWidth = ((box.maxWidth / columns) * dpr).clamp(320, 960).round();
      _watch();
      return CustomScrollView(key: const Key('cameras-grid'), slivers: [
        SliverToBoxAdapter(child: PageTitle('Caméras', sentence: cams.isEmpty ? null : _sentence(cams))),
        if (cams.isEmpty)
          const SliverToBoxAdapter(
            child: Padding(padding: EdgeInsets.only(top: 96), child: Text('Aucune caméra sur ce serveur.', textAlign: TextAlign.center, style: TextStyle(color: Palette.muted))),
          ),
        SliverPadding(
          padding: const EdgeInsets.fromLTRB(16, 16, 16, 28),
          sliver: SliverGrid.builder(
            gridDelegate: SliverGridDelegateWithFixedCrossAxisCount(crossAxisCount: columns, mainAxisSpacing: 14, crossAxisSpacing: 14, childAspectRatio: 16 / 9),
            itemCount: cams.length,
            itemBuilder: (_, i) => _tile(cams[i]),
          ),
        ),
      ]);
    });
  }

  static (String, String) _sentence(List<CameraInfo> cams) {
    final off = cams.where((c) => c.online == false).length;
    final rec = cams.where((c) => c.rec.recording).length;
    return (
      cams.length == 1 ? '1 caméra' : '${cams.length} caméras',
      [
        if (rec > 0) rec == 1 ? '1 enregistre' : '$rec enregistrent',
        if (off > 0) '$off hors ligne',
      ].map((s) => ' · $s').join(),
    );
  }

  Widget _tile(CameraInfo c) => Material(
        key: Key('camera-${c.id}'),
        color: Colors.black,
        borderRadius: BorderRadius.circular(22),
        clipBehavior: Clip.antiAlias,
        child: Stack(fit: StackFit.expand, children: [
          Hero(tag: 'camera-${c.id}', child: CameraImage(client: client, camera: c)),
          Positioned(
            left: 0,
            right: 0,
            bottom: 0,
            child: Container(
              padding: const EdgeInsets.fromLTRB(16, 30, 16, 12),
              decoration: const BoxDecoration(gradient: LinearGradient(begin: Alignment.topCenter, end: Alignment.bottomCenter, colors: [Colors.transparent, Color(0xB3000000)])),
              child: Row(children: [
                Icon(c.online == false ? Icons.videocam_off_rounded : Icons.circle, size: c.online == false ? 16 : 9, color: c.online == false ? Palette.off : (c.streaming != null ? Palette.accent : Palette.muted)),
                const SizedBox(width: 9),
                Expanded(
                  child: Text.rich(
                    TextSpan(text: c.name, children: [
                      if (c.room != null && c.room!.isNotEmpty && c.room!.toLowerCase() != c.name.toLowerCase())
                        TextSpan(text: '  ${c.room}', style: const TextStyle(color: Palette.muted, fontWeight: FontWeight.w400, fontSize: 13)),
                    ]),
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: const TextStyle(fontWeight: FontWeight.w700, fontSize: 16),
                  ),
                ),
              ]),
            ),
          ),
          Material(color: Colors.transparent, child: InkWell(onTap: () => _open(c))),
        ]),
      );
}
