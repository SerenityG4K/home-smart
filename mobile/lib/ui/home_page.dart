/// Écran principal : Maison, Caméras, Journal, Compte ; bandeaux (admin/admin, reconnexion). Chaque
/// onglet ne se redessine que si ce qu'il montre a changé, et seul l'onglet affiché est animé.
library;

import 'dart:async';

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../api/client.dart';
import '../platform/platform.dart';
import 'account_page.dart';
import 'cameras_page.dart';
import 'common.dart';
import 'devices_page.dart';
import 'journal_page.dart';
import 'tab_bar.dart';
import 'theme.dart';
import 'watch.dart';

class HomePage extends StatefulWidget {
  const HomePage({super.key, required this.client});
  final HomeSmartClient client;

  @override
  State<HomePage> createState() => _HomePageState();
}

class _HomePageState extends State<HomePage> with SingleTickerProviderStateMixin {
  static const _journal = 2;
  static const _account = 3;

  /// Une notification touchée ouvre le journal.
  int _tab = openedPage == 'journal' ? _journal : 0;

  /// Onglets déjà ouverts : les autres ne sont fabriqués qu'à leur première visite.
  late final Set<int> _seen = {_tab};
  late final _enter = AnimationController(vsync: this, duration: const Duration(milliseconds: 220), value: 1);
  late final StreamSubscription<void> _opened;
  final _body = GlobalKey();

  HomeSmartClient get client => widget.client;

  @override
  void initState() {
    super.initState();
    client.alerts.clearBadge();
    _opened = client.alerts.opened.listen((_) {
      if (mounted) {
        Navigator.popUntil(context, (r) => r.isFirst);
        _go(_journal);
      }
    });
  }

  @override
  void dispose() {
    unawaited(_opened.cancel());
    _enter.dispose();
    super.dispose();
  }

  void _go(int tab) {
    if (tab == _tab) {
      return;
    }
    setState(() {
      _tab = tab;
      _seen.add(tab);
    });
    unawaited(_enter.forward(from: 0));
  }

  late final _tabs = [
    const TabItem(key: Key('tab-devices'), icon: Icons.home_outlined, selectedIcon: Icons.home_rounded, label: 'Maison'),
    const TabItem(key: Key('tab-cameras'), icon: Icons.videocam_outlined, selectedIcon: Icons.videocam_rounded, label: 'Caméras'),
    TabItem(
      key: const Key('tab-journal'),
      icon: Icons.notifications_outlined,
      selectedIcon: Icons.notifications_rounded,
      label: 'Journal',
      badge: (icon) => Watch(
        client,
        select: () => client.unreadAlerts,
        builder: (_, unread) => Badge(isLabelVisible: unread > 0, label: Text(unread > 99 ? '99+' : '$unread'), backgroundColor: Palette.crit, textColor: Palette.sunInk, child: icon),
      ),
    ),
    const TabItem(key: Key('tab-account'), icon: Icons.person_outline_rounded, selectedIcon: Icons.person_rounded, label: 'Compte'),
  ];

  @override
  Widget build(BuildContext context) {
    // Tablette, navigateur d'un PC : les onglets passent sur le côté.
    final wide = MediaQuery.sizeOf(context).width >= 820;
    final content = KeyedSubtree(
      key: _body,
      child: SafeArea(
        bottom: false,
        child: Column(children: [
          RepaintBoundary(child: SessionBanners(client: client, onCredentials: _tab == _account ? null : () => _go(_account))),
          Expanded(
            // Écran large : les tuiles s'étalent, le texte garde une largeur lisible ; les titres
            // commencent tous au même endroit.
            child: Stack(fit: StackFit.expand, children: [for (final i in _seen) _page(i)]),
          ),
        ]),
      ),
    );
    return AnnotatedRegion<SystemUiOverlayStyle>(
      value: SystemUiOverlayStyle.light.copyWith(statusBarColor: Colors.transparent, systemNavigationBarColor: Palette.nav),
      child: Scaffold(
        body: wide ? Row(children: [_bar(vertical: true), Expanded(child: content)]) : content,
        bottomNavigationBar: wide ? null : _bar(),
      ),
    );
  }

  /// Contenu de chaque onglet, fabriqué une fois : changer d'onglet ne redessine que ce qui a changé.
  late final _pages = [
    DevicesPage(client: client),
    Watch(client, select: () => (client.camerasLoaded, CamerasPage.shown(client.cameras)), builder: (_, _) => CamerasPage(client: client)),
    Watch(client, select: () => (client.journalLoaded, client.journalRevision), builder: (_, _) => JournalPage(client: client)),
    Watch(client, select: () => (client.welcome, client.alertsView, client.alertsBlock, client.state.phase), builder: (_, _) => AccountPage(client: client)),
  ];

  late final _fade = CurvedAnimation(parent: _enter, curve: Curves.easeOut);
  late final _rise = Tween(begin: const Offset(0, 0.012), end: Offset.zero).animate(CurvedAnimation(parent: _enter, curve: Curves.easeOutCubic));

  Widget _page(int i) {
    final active = i == _tab;
    return Offstage(
      key: ValueKey(i),
      offstage: !active,
      child: TickerMode(
        enabled: active,
        child: FadeTransition(
          opacity: active ? _fade : kAlwaysCompleteAnimation,
          child: SlideTransition(position: active ? _rise : const AlwaysStoppedAnimation(Offset.zero), child: Align(alignment: Alignment.topLeft, child: ConstrainedBox(constraints: BoxConstraints(maxWidth: i < _journal ? 1240 : 760), child: RepaintBoundary(child: _pages[i])))),
        ),
      ),
    );
  }

  Widget _bar({bool vertical = false}) => HomeTabs(items: _tabs, selected: _tab, onSelected: _go, vertical: vertical);
}
