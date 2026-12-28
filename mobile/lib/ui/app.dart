/// L'app : écran de connexion ou écran principal selon la session ; connexion fermée quand l'app
/// passe en arrière-plan (batterie), reprise au retour.
library;

import 'package:material_ui/material_ui.dart';

import '../api/client.dart';
import 'home_page.dart';
import 'login_page.dart';
import 'theme.dart';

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
    _lifecycle = AppLifecycleListener(onHide: widget.client.pause, onShow: () {
      widget.client
        ..resume()
        ..alerts.clearBadge();
    });
  }

  @override
  void dispose() {
    _lifecycle.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => MaterialApp(
        title: 'HomeSmart',
        debugShowCheckedModeBanner: false,
        theme: buildTheme(),
        home: ListenableBuilder(
          listenable: widget.client,
          builder: (context, _) {
            final c = widget.client;
            final home = c.hasSession && const [LinkPhase.online, LinkPhase.offline, LinkPhase.connecting].contains(c.state.phase);
            return home ? HomePage(client: c) : LoginPage(client: c, initialServer: widget.initialServer);
          },
        ),
      );
}
