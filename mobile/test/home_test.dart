/// Écran principal : tuiles (un appui commande, « … » ouvre), garde-fous, valeur demandée tenue
/// jusqu'à la confirmation, et aucun dessin quand rien ne change.
library;

import 'package:flutter/rendering.dart' show debugOnProfilePaint;
import 'package:flutter_test/flutter_test.dart';
import 'package:homesmart_mobile/api/client.dart';
import 'package:homesmart_mobile/api/ha.dart' show HaDevice;
import 'package:homesmart_mobile/api/models.dart';
import 'package:homesmart_mobile/api/profile.dart';
import 'package:homesmart_mobile/ui/cameras_page.dart';
import 'package:homesmart_mobile/ui/home_page.dart';
import 'package:homesmart_mobile/ui/theme.dart';
import 'package:homesmart_mobile/ui/tile.dart';
import 'package:homesmart_mobile/ui/watch.dart';
import 'package:material_ui/material_ui.dart';

/// Session ouverte, sans réseau : les commandes sont notées, les appareils changent à la demande.
class FakeHome extends HomeSmartClient {
  FakeHome() : super(store: MemoryProfileStore(), clientName: 'essai') {
    state = const LinkState(LinkPhase.online);
    welcome = Welcome.fromJson({'user': 'camille', 'perms': ['view', 'control', 'cameras', 'settings'], 'server': {'version': '0', 'host': 'maison'}});
    devicesLoaded = camerasLoaded = journalLoaded = true;
  }

  final sent = <(String, bool, String)>[];

  @override
  Future<void> power(String id, bool on, String dp) async => sent.add((id, on, dp));

  /// Mouvements demandés à une caméra (« stop » pour l'arrêt).
  final moves = <String>[];

  @override
  Future<void> cameraMove(String id, double pan, double tilt) async => moves.add('$pan $tilt');

  @override
  Future<void> cameraStop(String id) async => moves.add('stop');

  /// Question que le serveur pose avant d'allumer un appareil d'intégration.
  String? question;
  final haSent = <(bool, bool)>[];

  @override
  Future<String?> haPower(String id, bool on, {bool confirmed = false}) async {
    haSent.add((on, confirmed));
    await Future<void>.delayed(const Duration(milliseconds: 300));
    return confirmed ? null : question;
  }

  @override
  void setWatch(String owner, List<Object?> cams) {}

  void show(List<Map<String, Object?>> list) {
    devices = [for (final d in list) DeviceBrief.fromJson(d)];
    notifyListeners();
  }
}

Map<String, Object?> plug(String id, String name, bool on, {double? watts, bool confirm = false, bool pc = false, int outputs = 1}) => {
      'id': id, 'name': name, 'room': 'Salon', 'kind': outputs > 1 ? 'switch' : 'plug', 'kind_label': 'Prise', 'online': true, 'on': on, 'summary': on ? 'Allumée' : 'Éteinte',
      'outputs': [for (var i = 1; i <= outputs; i++) {'dp': '$i', 'label': 'Sortie $i', 'on': on}],
      'power_w': ?watts, 'confirm_on': confirm, 'powers_pc': pc,
    };

void main() {
  Future<FakeHome> open(WidgetTester tester, List<Map<String, Object?>> devices) async {
    tester.view.physicalSize = const Size(1080, 2280);
    tester.view.devicePixelRatio = 2.625;
    addTearDown(tester.view.reset);
    final client = FakeHome()..show(devices);
    await tester.pumpWidget(MaterialApp(theme: buildTheme(), home: HomePage(client: client)));
    await tester.pump(const Duration(milliseconds: 400));
    return client;
  }

  DeviceTile tile(WidgetTester tester, String id) => tester.widget<DeviceTile>(find.descendant(of: find.byKey(Key('device-$id')), matching: find.byType(DeviceTile)));

  testWidgets('un appui allume tout de suite, et la tuile attend l\'appareil sans clignoter', (tester) async {
    final client = await open(tester, [plug('tv', 'Prise TV', false, watts: 0)]);
    expect((tile(tester, 'tv').lit, tile(tester, 'tv').state), (false, 'Éteinte'));
    await tester.tap(find.byKey(const Key('device-tv')));
    await tester.pump();
    expect(client.sent, [('tv', true, '1')]);
    expect((tile(tester, 'tv').lit, tile(tester, 'tv').state), (true, 'Allumée'));
    // Une lecture partie avant la commande revient avec l'ancien état.
    client.show([plug('tv', 'Prise TV', false, watts: 0)]);
    await tester.pump(const Duration(seconds: 1));
    expect(tile(tester, 'tv').lit, isTrue);
    client.show([plug('tv', 'Prise TV', true, watts: 48)]);
    await tester.pump();
    expect((tile(tester, 'tv').lit, tile(tester, 'tv').state), (true, '48 W'));
    await tester.pump(const Duration(seconds: 5));
    expect(tile(tester, 'tv').lit, isTrue);
  });

  testWidgets('un appareil qui n\'obéit pas reprend son état réel', (tester) async {
    await open(tester, [plug('tv', 'Prise TV', false)]);
    await tester.tap(find.byKey(const Key('device-tv')));
    await tester.pump(const Duration(seconds: 3));
    expect(tile(tester, 'tv').lit, isTrue);
    await tester.pump(const Duration(seconds: 2));
    expect(tile(tester, 'tv').lit, isFalse);
  });

  testWidgets('« … » et l\'appui long ouvrent le détail sans rien commander', (tester) async {
    final client = await open(tester, [plug('tv', 'Prise TV', true, watts: 48)]);
    await tester.tap(find.byKey(const Key('more-tv')));
    await tester.pumpAndSettle();
    expect(find.byKey(const Key('device-sheet')), findsOneWidget);
    await tester.tapAt(const Offset(200, 60));
    await tester.pumpAndSettle();
    await tester.longPress(find.byKey(const Key('device-tv')));
    await tester.pumpAndSettle();
    expect(find.byKey(const Key('device-sheet')), findsOneWidget);
    expect(client.sent, isEmpty);
    // Du panneau, la commande part bien.
    await tester.tap(find.text('Éteint'));
    await tester.pump();
    expect(client.sent, [('tv', false, '1')]);
    await tester.pump(const Duration(seconds: 5));
  });

  testWidgets('une multiprise s\'ouvre : un appui ne coupe jamais toutes ses sorties', (tester) async {
    final client = await open(tester, [plug('bureau', 'Multiprise', true, outputs: 3)]);
    expect(tile(tester, 'bureau').state, '3 sur 3');
    await tester.tap(find.byKey(const Key('device-bureau')));
    await tester.pumpAndSettle();
    expect(client.sent, isEmpty);
    await tester.tap(find.byKey(const Key('switch-bureau-2')));
    await tester.pump();
    expect(client.sent, [('bureau', false, '2')]);
    await tester.pump(const Duration(seconds: 5));
  });

  testWidgets('garde-fous : allumer un chauffage, couper le PC du serveur', (tester) async {
    final client = await open(tester, [plug('chauffage', 'Chauffage', false, confirm: true), plug('pc', 'Prise du PC', true, pc: true)]);
    for (final (id, question) in const [('chauffage', 'Allumer « Chauffage » ?'), ('pc', 'Couper « Prise du PC » ?')]) {
      await tester.tap(find.byKey(Key('device-$id')));
      await tester.pumpAndSettle();
      expect(find.text(question), findsOneWidget);
      await tester.tap(find.text('Annuler'));
      await tester.pumpAndSettle();
    }
    expect(client.sent, isEmpty);
  });

  testWidgets('un radiateur ne s\'affiche pas allumé tant que la question est posée', (tester) async {
    final client = await open(tester, []);
    client
      ..haDevices = [HaDevice.fromJson({'id': 'ha-1', 'entry': 'e', 'domain': 'tado', 'integration': 'Tado', 'name': 'Radiateur', 'room': 'Chambre', 'online': true, 'on': false, 'main': 'climate.r', 'kind': 'climate', 'summary': '18 °C', 'confirm_on': true, 'entities': [{'id': 'climate.r', 'kind': 'climate', 'name': 'Radiateur', 'ok': true, 'controls': [{'key': 'mode', 'type': 'choice', 'label': 'Mode', 'value': 'off'}]}]})]
      ..question = 'Allumer « Radiateur » ?'
      ..notifyListeners();
    await tester.pump();
    DeviceTile heater() => tester.widget<DeviceTile>(find.descendant(of: find.byKey(const Key('ha-ha-1')), matching: find.byType(DeviceTile)));
    expect(heater().onMore, isNotNull, reason: 'un appui le commande');
    await tester.tap(find.byKey(const Key('ha-ha-1')));
    await tester.pump(const Duration(milliseconds: 100));
    expect(heater().lit, isFalse, reason: 'le serveur n\'a pas encore répondu');
    await tester.pump(const Duration(milliseconds: 300));
    await tester.pumpAndSettle();
    expect(find.text('Allumer « Radiateur » ?'), findsOneWidget);
    expect((heater().lit, heater().state), (false, '18 °C'));
    await tester.tap(find.text('Annuler'));
    await tester.pumpAndSettle();
    expect(heater().lit, isFalse);
    expect(client.haSent, [(true, false)]);
    // Accepté : allumé tout de suite, envoyé avec l'accord.
    await tester.tap(find.byKey(const Key('ha-ha-1')));
    await tester.pump(const Duration(milliseconds: 400));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Continuer'));
    await tester.pump();
    expect((heater().lit, client.haSent.last), (true, (true, true)));
    await tester.pump(const Duration(seconds: 5));
  });

  testWidgets('la maison en une phrase', (tester) async {
    await open(tester, [plug('a', 'A', true, watts: 48), plug('b', 'B', false, watts: 0), {...plug('c', 'C', true), 'online': false}]);
    expect(find.text('1 appareil allumé · 48 W en ce moment · 1 appareil hors ligne', findRichText: true), findsOneWidget);
  });

  testWidgets('rien ne se dessine quand rien ne change, même après la visite d\'une caméra en attente', (tester) async {
    final client = await open(tester, [plug('tv', 'Prise TV', true, watts: 48)]);
    client.cameras = [CameraInfo.fromJson({'id': 'salon', 'name': 'Salon'})];
    await tester.tap(find.byKey(const Key('tab-cameras')));
    await tester.pump(const Duration(milliseconds: 400));
    expect(find.byType(CircularProgressIndicator), findsOneWidget);
    expect(tester.binding.hasScheduledFrame, isTrue, reason: 'l\'attente tourne');
    await tester.tap(find.byKey(const Key('tab-devices')));
    await tester.pump(const Duration(seconds: 1));
    await tester.pump(const Duration(seconds: 1));
    expect(tester.binding.hasScheduledFrame, isFalse, reason: 'l\'onglet caché continuait de tourner');
  });

  testWidgets('tourner le téléphone, une flèche tenue, arrête la caméra ; l\'image passe en plein écran', (tester) async {
    final client = await open(tester, []);
    client.cameras = [CameraInfo.fromJson({'id': 'salon', 'name': 'Salon', 'ptz': true})];
    await tester.tap(find.byKey(const Key('tab-cameras')));
    await tester.pump(const Duration(milliseconds: 400));
    await tester.tap(find.descendant(of: find.byKey(const Key('cameras-grid')), matching: find.byType(InkWell)).first);
    await tester.pump(const Duration(milliseconds: 100));
    await tester.pump(const Duration(milliseconds: 600));
    await tester.startGesture(tester.getCenter(find.byIcon(Icons.keyboard_arrow_left_rounded)));
    await tester.pump(const Duration(milliseconds: 200));
    expect(client.moves, hasLength(1));
    tester.view.physicalSize = const Size(2280, 1080);
    await tester.pump(const Duration(milliseconds: 300));
    expect(client.moves.last, 'stop');
    expect(find.byKey(const Key('recordings')), findsNothing);
    expect(find.byKey(const Key('snapshot')), findsOneWidget);
    await tester.pump(const Duration(seconds: 1));
  });

  testWidgets('le journal caché supporte que sa liste soit vidée (déconnexion)', (tester) async {
    final client = await open(tester, []);
    client.journal.addAll([for (var i = 60; i > 0; i--) JournalEntry(id: i, at: DateTime(2026, 12, 20, 10), level: Level.info, source: 'User', device: '', deviceName: '', message: 'Entrée $i', by: 'essai')]);
    await tester.tap(find.byKey(const Key('tab-journal')));
    await tester.pump(const Duration(milliseconds: 400));
    expect(find.textContaining('Entrée 60'), findsOneWidget);
    await tester.tap(find.byKey(const Key('tab-devices')));
    await tester.pump(const Duration(milliseconds: 400));
    client.journal.clear();
    // Écran agrandi : la liste cachée se remet en page et demande d'autres lignes.
    tester.view.physicalSize = const Size(1080, 4000);
    await tester.pump(const Duration(milliseconds: 400));
    expect(tester.takeException(), isNull);
  });

  testWidgets('une nouvelle mesure ne redessine que sa tuile', (tester) async {
    final client = await open(tester, [plug('tv', 'Prise TV', true, watts: 48), plug('lampe', 'Lampe', true, watts: 8)]);
    final (tv, lampe) = (tile(tester, 'tv'), tile(tester, 'lampe'));
    client.show([plug('tv', 'Prise TV', true, watts: 52), plug('lampe', 'Lampe', true, watts: 8)]);
    await tester.pump();
    expect(tile(tester, 'tv').state, '52 W');
    expect(identical(tile(tester, 'tv'), tv), isFalse);
    expect(identical(tile(tester, 'lampe'), lampe), isTrue);
    expect(find.text('2 appareils allumés · 60 W en ce moment', findRichText: true), findsOneWidget);
    // Un appareil de plus : la page se recompose.
    client.show([plug('tv', 'Prise TV', true, watts: 52), plug('lampe', 'Lampe', true, watts: 8), plug('radio', 'Radio', false)]);
    await tester.pump();
    expect(find.byKey(const Key('device-radio')), findsOneWidget);
  });

  testWidgets('un garde-fou posé entre-temps vaut dès l\'appui suivant', (tester) async {
    final client = await open(tester, [plug('tv', 'Prise TV', false)]);
    client.show([plug('tv', 'Prise TV', false, confirm: true)]);
    await tester.pump();
    await tester.tap(find.byKey(const Key('device-tv')));
    await tester.pumpAndSettle();
    expect(find.text('Allumer « Prise TV » ?'), findsOneWidget);
    expect(client.sent, isEmpty);
  });

  testWidgets('changer d\'onglet ne repeint que la barre et la page qui arrive', (tester) async {
    final client = await open(tester, [plug('tv', 'Prise TV', true, watts: 48)]);
    for (final t in ['tab-cameras', 'tab-journal', 'tab-account', 'tab-devices']) {
      await tester.tap(find.byKey(Key(t)));
      await tester.pumpAndSettle();
    }
    var painted = 0;
    debugOnProfilePaint = (_) => painted++;
    try {
      await tester.tap(find.byKey(const Key('tab-journal')));
      for (var i = 0; i < 40; i++) {
        await tester.pump(const Duration(milliseconds: 16));
      }
    } finally {
      debugOnProfilePaint = null;
    }
    // La barre de Material en repeignait près de 2 800.
    expect(painted, inInclusiveRange(1, 1400));
    // L'onglet choisi se dit aux lecteurs d'écran, avec sa place.
    final semantics = tester.ensureSemantics();
    await tester.pump();
    expect(tester.getSemantics(find.byKey(const Key('tab-journal'))), isSemantics(label: 'Journal', hint: 'Onglet 3 sur 4', isButton: true, isSelected: true, hasTapAction: true));
    expect(tester.getSemantics(find.byKey(const Key('tab-devices'))), isSemantics(label: 'Maison', isSelected: false));
    semantics.dispose();
    expect(client.sent, isEmpty);
  });

  testWidgets('les mesures d\'un flux ne reconstruisent pas la page des caméras', (tester) async {
    final client = await open(tester, []);
    CameraInfo cam({String? streaming = 'sub', String? notice, bool online = true}) => CameraInfo.fromJson({'id': 'salon', 'name': 'Salon', 'online': online, 'streaming': streaming, 'notice': notice});
    client.cameras = [cam()];
    await tester.tap(find.byKey(const Key('tab-cameras')));
    await tester.pump(const Duration(milliseconds: 400));
    CamerasPage page() => tester.widget<CamerasPage>(find.byType(CamerasPage));
    final before = page();
    client
      ..cameras = [cam(notice: 'débit réduit')]
      ..notifyListeners();
    await tester.pump();
    expect(page(), same(before));
    client
      ..cameras = [cam(online: false)]
      ..notifyListeners();
    await tester.pump();
    expect(page(), isNot(same(before)));
    expect(find.text('1 caméra · 1 hors ligne', findRichText: true), findsOneWidget);
    await tester.tap(find.byKey(const Key('tab-devices')));
    await tester.pump(const Duration(seconds: 1));
  });

  testWidgets('un écran caché attend d\'être revu pour se redessiner', (tester) async {
    final source = ValueNotifier(1);
    var drawn = 0;
    final shown = ValueNotifier(true);
    final watch = Watch(source, select: () => source.value ~/ 10, builder: (_, v) {
      drawn++;
      return Text('$v', textDirection: TextDirection.ltr);
    });
    await tester.pumpWidget(ListenableBuilder(listenable: shown, builder: (_, _) => TickerMode(enabled: shown.value, child: watch)));
    source.value = 2;
    await tester.pump();
    expect(drawn, 1, reason: 'ce qui est lu n\'a pas changé');
    shown.value = false;
    await tester.pump();
    source.value = 20;
    await tester.pump();
    expect(drawn, 1);
    shown.value = true;
    await tester.pump();
    expect((drawn, find.text('2').evaluate().length), (2, 1));
  });
}
