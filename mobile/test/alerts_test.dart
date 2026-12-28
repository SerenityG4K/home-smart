/// Alertes app fermée : accord entre le navigateur et le serveur, et page de réglage.
library;

import 'package:flutter_test/flutter_test.dart';
import 'package:homesmart_mobile/api/alerts.dart';
import 'package:homesmart_mobile/api/client.dart';
import 'package:homesmart_mobile/api/profile.dart';
import 'package:homesmart_mobile/platform/browser_name.dart';
import 'package:homesmart_mobile/platform/platform.dart';
import 'package:homesmart_mobile/ui/alerts_page.dart';
import 'package:homesmart_mobile/ui/theme.dart';
import 'package:material_ui/material_ui.dart';

/// Navigateur simulé.
class FakeAlerts implements DeviceAlerts {
  AlertsBlock? block;
  String? endpoint;
  int _made = 0;

  @override
  Future<AlertsBlock?> blocked() async => block;
  @override
  Future<PushKeys?> current() async => endpoint == null ? null : PushKeys(endpoint!, 'p', 'a');
  @override
  Future<PushKeys> enable(String serverKey) async {
    if (block != null) {
      throw AlertsFailure('Notifications refusées', block);
    }
    endpoint ??= 'appareil-${++_made}';
    return PushKeys(endpoint!, 'p', 'a');
  }

  @override
  Future<void> disable() async => endpoint = null;
  @override
  Stream<void> get opened => const Stream.empty();
  @override
  void clearBadge() {}
}

/// Serveur simulé : la liste des appareils prévenus.
class FakeServer extends HomeSmartClient {
  FakeServer(FakeAlerts alerts, ProfileStore store) : super(store: store, clientName: 'essai', alerts: alerts) {
    state = const LinkState(LinkPhase.online);
  }

  final Map<String, String> told = {'tablette': 'warning'};
  final List<String> calls = [];
  String? dead;

  @override
  Future<Object?> call(String method, [List<Object?> args = const [], Duration timeout = const Duration(seconds: 30)]) async {
    calls.add(method);
    String? mine;
    switch (method) {
      case 'push_state':
        mine = args[0] as String?;
      case 'push_subscribe':
        mine = (args[0]! as Map)['endpoint'] as String;
        told[mine] = args[1]! as String;
      case 'push_remove':
        told.remove(args[0]);
        return null;
      case 'push_test':
        // Abonnement rompu côté service : le serveur le retire, et le dit.
        if (args[0] == dead) {
          told.remove(dead);
          throw CallError('cet appareil n\'est plus abonné');
        }
        return null;
    }
    return {
      'key': 'clé',
      'devices': [
        for (final MapEntry(:key, :value) in told.entries) {'id': key, 'client': 'HomeSmart Web ($key)', 'level': value, 'current': key == mine, 'since': '2026-12-27T10:00:00Z', 'last': null},
      ],
    };
  }
}

void main() {
  late FakeAlerts browser;
  late MemoryProfileStore store;
  late FakeServer server;

  setUp(() {
    browser = FakeAlerts();
    store = MemoryProfileStore();
    server = FakeServer(browser, store);
  });

  Future<void> enabled() async {
    await server.syncAlerts();
    await server.enableAlerts(AlertLevel.critical);
    expect(server.alertsView!.current!.level, AlertLevel.critical);
  }

  test('activées, changées, coupées', () async {
    await enabled();
    await server.enableAlerts(AlertLevel.warning);
    expect(server.told['appareil-1'], 'warning');
    expect((await store.loadAlerts())!.level, 'warning');
    await server.disableAlerts();
    expect(server.told.keys, ['tablette']);
    expect((browser.endpoint, await store.loadAlerts()), (null, null));
  });

  test('abonnement renouvelé par le navigateur : le serveur l\'apprend', () async {
    await enabled();
    browser.endpoint = 'nouveau';
    await server.syncAlerts();
    expect(server.told['nouveau'], 'critical');
    expect(server.alertsView!.current, isNotNull);
  });

  test('retiré depuis un autre appareil : coupé ici aussi, et pas remis', () async {
    await enabled();
    server.told.remove('appareil-1');
    await server.syncAlerts();
    expect((browser.endpoint, await store.loadAlerts(), server.alertsView!.current), (null, null, null));
    await server.syncAlerts(loggedIn: true);
    expect(server.told.keys, ['tablette']);
  });

  test('session rouverte par mot de passe : les alertes reviennent', () async {
    await enabled();
    server.told.remove('appareil-1');
    await server.syncAlerts(loggedIn: true);
    expect(server.told['appareil-1'], 'critical');
  });

  test('alerte d\'essai sur un abonnement mort : renouvelé, sinon montré coupé', () async {
    await enabled();
    server.dead = 'appareil-1';
    browser.endpoint = null;
    await server.testAlert();
    expect((server.told['appareil-2'], server.calls.last), ('critical', 'push_test'));
    server.dead = 'appareil-2';
    await expectLater(server.testAlert(), throwsA(isA<CallError>()));
    expect((server.alertsView!.current, browser.endpoint, await store.loadAlerts()), (null, null, null));
  });

  test('notifications refusées : dit, rien d\'enregistré', () async {
    await server.syncAlerts();
    browser.block = AlertsBlock.denied;
    await expectLater(server.enableAlerts(AlertLevel.critical), throwsA(isA<AlertsFailure>()));
    expect((server.alertsBlock, await store.loadAlerts()), (AlertsBlock.denied, null));
  });

  testWidgets('page Alertes : activer, choisir, essayer, retirer un autre appareil', (tester) async {
    await tester.binding.setSurfaceSize(const Size(420, 1100));
    addTearDown(() => tester.binding.setSurfaceSize(null));
    await tester.pumpWidget(MaterialApp(theme: buildTheme(), home: AlertsPage(client: server)));
    await tester.pumpAndSettle();
    expect(find.byKey(const Key('alerts-test')), findsNothing);
    await tester.tap(find.byKey(const Key('alerts-on')));
    await tester.pumpAndSettle();
    expect(server.told['appareil-1'], 'critical');
    await tester.tap(find.byKey(const Key('alerts-warning')));
    await tester.pumpAndSettle();
    expect(server.told['appareil-1'], 'warning');
    await tester.tap(find.byKey(const Key('alerts-test')));
    await tester.pumpAndSettle();
    expect(server.calls.last, 'push_test');
    await tester.tap(find.byTooltip('Ne plus prévenir'));
    await tester.pumpAndSettle();
    await tester.tap(find.widgetWithText(FilledButton, 'Ne plus prévenir'));
    await tester.pumpAndSettle();
    expect(server.told.keys, ['appareil-1']);
  });

  testWidgets('chaque empêchement a son explication', (tester) async {
    await tester.binding.setSurfaceSize(const Size(420, 1100));
    addTearDown(() => tester.binding.setSurfaceSize(null));
    for (final block in AlertsBlock.values) {
      browser.block = block;
      await tester.pumpWidget(MaterialApp(theme: buildTheme(), home: AlertsPage(key: ValueKey(block), client: server)));
      await tester.pumpAndSettle();
      expect(find.byKey(Key('alerts-${block.name}')), findsOneWidget);
      expect(find.byKey(const Key('alerts-on')), findsNothing);
    }
  });

  test('nom du navigateur', () {
    const mac = 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15';
    expect(browserLabel('Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Mobile/15E148', 5), 'iPhone');
    expect(browserLabel(mac, 5), 'iPad');
    expect(browserLabel(mac, 0), 'Safari, Mac');
    expect(browserLabel('Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36 Edg/140.0.0.0', 0), 'Edge, Windows');
    expect(browserLabel('Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Mobile Safari/537.36', 5), 'Chrome, Android');
    expect(browserLabel('Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0', 0), 'Firefox, Linux');
    expect(browserLabel('', 0), 'navigateur');
  });

  group('déconnexion', () {
    final asked = <String>[];
    setUp(asked.clear);
    HomeSmartClient page(ProfileStore store, List<bool> answers) => HomeSmartClient(
          store: store,
          clientName: 'essai',
          alerts: FakeAlerts(),
          closePage: (session) async {
            asked.add(session);
            return answers.isEmpty || answers.removeAt(0);
          },
          closeAgainAfter: const Duration(milliseconds: 20),
        );

    test('serveur injoignable : dit, puis finie dès qu\'il répond', () async {
      final store = MemoryProfileStore();
      await store.saveToken('cookie:abcd1234');
      final answers = [false, false];
      final c = page(store, answers);
      await c.logout();
      expect(c.state.phase, LinkPhase.loggedOut);
      expect(c.state.reason, HomeSmartClient.unfinishedLogout);
      expect(await store.loadUnfinishedLogout(), isNotNull);
      expect(await store.loadToken(), isNull);
      await Future<void>.delayed(const Duration(milliseconds: 200));
      expect(asked, hasLength(3));
      expect(await store.loadUnfinishedLogout(), isNull);
      expect(c.state.reason, isNull);
      c.dispose();
    });

    test('page fermée entre-temps : finie à l\'ouverture suivante, avant toute reprise', () async {
      final store = MemoryProfileStore();
      await store.saveUnfinishedLogout('abcd1234');
      // Le mot remis à la main dans le navigateur ne rouvre pas la session.
      await store.saveToken('cookie:abcd1234');
      final c = page(store, [false]);
      await c.start();
      expect((c.state.phase, c.state.reason), (LinkPhase.loggedOut, HomeSmartClient.unfinishedLogout));
      expect(await store.loadToken(), isNull);
      await Future<void>.delayed(const Duration(milliseconds: 100));
      expect(asked, ['abcd1234', 'abcd1234']);
      expect(await store.loadUnfinishedLogout(), isNull);
      c.dispose();
    });

    test('une session ouverte depuis dans un autre onglet reste', () async {
      final store = MemoryProfileStore();
      await store.saveUnfinishedLogout('abcd1234');
      await store.saveToken('cookie:nouvelle');
      final c = page(store, []);
      await c.start();
      expect(asked, ['abcd1234'], reason: 'seulement l\'ancienne');
      expect(await store.loadToken(), 'cookie:nouvelle');
      expect(c.state.reason, isNot(HomeSmartClient.unfinishedLogout));
      c.dispose();
    });
  });
}
