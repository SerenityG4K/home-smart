/// L'app : écran de connexion ou écran principal selon la session ; connexion fermée quand l'app
/// passe en arrière-plan (batterie), reprise au retour.
library;

import 'package:material_ui/material_ui.dart';

import '../api/client.dart';
import 'camera_image.dart';
import 'home_page.dart';
import 'login_page.dart';
import 'theme.dart';
import 'watch.dart';

class HomeSmartApp extends StatefulWidget {
  const HomeSmartApp({super.key, required this.client, this.initialServer});
  final HomeSmartClient client;
  final String? initialServer;

  @override
  State<HomeSmartApp> createState() => _HomeSmartAppState();
}

class _HomeSmartAppState extends State<HomeSmartApp> {
  late final AppLifecycleListener _lifecycle;

  @override
  void initState() {
    super.initState();
    widget.client.addListener(_forget);
    _lifecycle = AppLifecycleListener(onHide: widget.client.pause, onShow: () {
      widget.client
        ..resume()
        ..alerts.clearBadge();
    });
  }

  /// Session fermée : les images des caméras ne restent pas en mémoire.
  void _forget() {
    if (!widget.client.hasSession) {
      CameraFeed.forget(widget.client);
    }
  }

  @override
  void dispose() {
    widget.client.removeListener(_forget);
    _lifecycle.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => MaterialApp(
        title: 'HomeSmart',
        debugShowCheckedModeBanner: false,
        theme: buildTheme(),
        home: Watch(
          widget.client,
          select: _atHome,
          builder: (context, home) => AnimatedSwitcher(
            duration: const Duration(milliseconds: 260),
            child: home
                ? HomePage(key: const ValueKey('maison'), client: widget.client)
                : ListenableBuilder(key: const ValueKey('connexion'), listenable: widget.client, builder: (_, _) => LoginPage(client: widget.client, initialServer: widget.initialServer)),
          ),
        ),
      );

  bool _atHome() {
    final c = widget.client;
    return c.hasSession && const [LinkPhase.online, LinkPhase.offline, LinkPhase.connecting].contains(c.state.phase);
  }
}
