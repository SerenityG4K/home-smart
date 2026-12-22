/// Grille des caméras en direct (flux léger, image réduite à la taille de la vignette). Seules les
/// caméras de l'onglet affiché sont regardées.
library;

import 'package:material_ui/material_ui.dart';

import '../api/client.dart';
import '../api/models.dart';
import '../api/protocol.dart';
import 'camera_image.dart';
import 'camera_page.dart';
import 'common.dart';
import 'theme.dart';

class CamerasPage extends StatefulWidget {
  const CamerasPage({super.key, required this.client, required this.active});
  final HomeSmartClient client;

  /// L'onglet est affiché.
  final bool active;

  @override
  State<CamerasPage> createState() => _CamerasPageState();
}

class _CamerasPageState extends State<CamerasPage> {
  bool _covered = false;
  int _tileWidth = 640;

  HomeSmartClient get client => widget.client;

  void _watch() {
    final cams = (widget.active && !_covered) ? client.cameras : const <CameraInfo>[];
    client.setWatch('grid', [for (final c in cams) WatchCam(c.id, maxWidth: _tileWidth)]);
  }

  @override
  void dispose() {
    client.setWatch('grid', const []);
    super.dispose();
  }

  Future<void> _open(CameraInfo c) async {
    setState(() => _covered = true);
    _watch();
    await Navigator.of(context).push(MaterialPageRoute<void>(builder: (_) => CameraPage(client: client, cameraId: c.id)));
    if (mounted) {
      setState(() => _covered = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    final cams = client.cameras;
    if (!client.camerasLoaded) {
      return const Waiting('Lecture des caméras…');
    }
    if (cams.isEmpty) {
      return const Center(child: Text('Aucune caméra sur ce serveur.', style: TextStyle(color: Palette.muted)));
    }
    return LayoutBuilder(builder: (context, box) {
      final columns = box.maxWidth > 760 ? 2 : 1;
      final dpr = MediaQuery.devicePixelRatioOf(context);
      _tileWidth = ((box.maxWidth / columns) * dpr).clamp(320, 960).round();
      _watch();
      return GridView.builder(
        key: const Key('cameras-grid'),
        padding: const EdgeInsets.fromLTRB(14, 12, 14, 24),
        gridDelegate: SliverGridDelegateWithFixedCrossAxisCount(crossAxisCount: columns, mainAxisSpacing: 12, crossAxisSpacing: 12, childAspectRatio: 16 / 10.5),
        itemCount: cams.length,
        itemBuilder: (_, i) => _tile(cams[i]),
      );
    });
  }

  Widget _tile(CameraInfo c) => ClipRRect(
        key: Key('camera-${c.id}'),
        borderRadius: BorderRadius.circular(18),
        child: Material(
          color: Colors.black,
          child: InkWell(
            onTap: () => _open(c),
            child: Stack(fit: StackFit.expand, children: [
              CameraImage(client: client, camera: c),
              Positioned(
                left: 0,
                right: 0,
                bottom: 0,
                child: Container(
                  padding: const EdgeInsets.fromLTRB(14, 24, 14, 10),
                  decoration: const BoxDecoration(gradient: LinearGradient(begin: Alignment.topCenter, end: Alignment.bottomCenter, colors: [Colors.transparent, Color(0xCC000000)])),
                  child: Row(children: [
                    Expanded(
                      child: Column(crossAxisAlignment: CrossAxisAlignment.start, mainAxisSize: MainAxisSize.min, children: [
                        Text(c.name, style: const TextStyle(fontWeight: FontWeight.w600, fontSize: 15)),
                        if (c.room != null && c.room!.isNotEmpty && c.room!.toLowerCase() != c.name.toLowerCase())
                          Text(c.room!, style: const TextStyle(color: Palette.muted, fontSize: 12)),
                      ]),
                    ),
                    Icon(c.online == false ? Icons.videocam_off_rounded : Icons.fiber_manual_record_rounded,
                        size: 14, color: c.online == false ? Palette.faint : (c.streaming != null ? Palette.accent : Palette.muted)),
                  ]),
                ),
              ),
            ]),
          ),
        ),
      );
}
