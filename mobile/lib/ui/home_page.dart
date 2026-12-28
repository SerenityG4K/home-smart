/// Écran principal : Appareils, Caméras, Journal, Compte ; bandeaux (admin/admin, reconnexion).
library;

import 'dart:async';

import 'package:material_ui/material_ui.dart';

import '../api/client.dart';
import '../platform/platform.dart';
import 'account_page.dart';
import 'cameras_page.dart';
import 'common.dart';
import 'devices_page.dart';
import 'journal_page.dart';
import 'theme.dart';

class HomePage extends StatefulWidget {
  const HomePage({super.key, required this.client});
  final HomeSmartClient client;

  @override
  State<HomePage> createState() => _HomePageState();
}

class _HomePageState extends State<HomePage> {
  static const _journal = 2;

  /// Une notification touchée ouvre le journal.
  int _tab = openedPage == 'journal' ? _journal : 0;
  late final StreamSubscription<void> _opened;

  @override
  void initState() {
    super.initState();
    widget.client.alerts.clearBadge();
    _opened = widget.client.alerts.opened.listen((_) {
      if (!mounted) {
        return;
      }
      Navigator.popUntil(context, (r) => r.isFirst);
      setState(() => _tab = _journal);
    });
  }

  @override
  void dispose() {
    unawaited(_opened.cancel());
    super.dispose();
  }

  static const _titles = ['Appareils', 'Caméras', 'Journal', 'Compte'];

  @override
  Widget build(BuildContext context) {
    final client = widget.client;
    final unread = client.unreadAlerts;
    return Scaffold(
      appBar: AppBar(title: Text(_titles[_tab], style: const TextStyle(fontWeight: FontWeight.w700))),
      body: Column(children: [
        SessionBanners(client: client),
        Expanded(
          child: client.welcome == null
              ? const Waiting('Connexion au serveur…')
              // Tablette, navigateur d'un PC : les cartes restent d'une largeur lisible.
              : Center(
                  child: ConstrainedBox(
                    constraints: const BoxConstraints(maxWidth: 760),
                    child: IndexedStack(index: _tab, children: [
                      DevicesPage(client: client),
                      CamerasPage(client: client, active: _tab == 1),
                      _tab == _journal ? JournalPage(client: client) : const SizedBox.shrink(),
                      AccountPage(client: client),
                    ]),
                  ),
                ),
        ),
      ]),
      bottomNavigationBar: NavigationBar(
        selectedIndex: _tab,
        onDestinationSelected: (i) => setState(() => _tab = i),
        destinations: [
          const NavigationDestination(key: Key('tab-devices'), icon: Icon(Icons.power_settings_new_rounded), label: 'Appareils'),
          const NavigationDestination(key: Key('tab-cameras'), icon: Icon(Icons.videocam_rounded), label: 'Caméras'),
          NavigationDestination(
            key: const Key('tab-journal'),
            icon: Badge(isLabelVisible: unread > 0, label: Text('$unread'), backgroundColor: Palette.crit, child: const Icon(Icons.notifications_rounded)),
            label: 'Journal',
          ),
          const NavigationDestination(key: Key('tab-account'), icon: Icon(Icons.person_rounded), label: 'Compte'),
        ],
      ),
    );
  }
}
