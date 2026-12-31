/// Parcours de l'app contre un serveur de démonstration, avec une capture de chaque écran
/// (renvoyées au pilote, qui les écrit en PNG) :
///
///   flutter drive --driver test_driver/integration_test.dart --target integration_test/app_test.dart \
///     --dart-define=HOMESMART_TEST_SERVER=https://127.0.0.1:8131 -d APPAREIL
library;

import 'dart:convert';
import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/rendering.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:homesmart_mobile/api/client.dart';
import 'package:homesmart_mobile/api/profile.dart';
import 'package:homesmart_mobile/ui/app.dart';
import 'package:integration_test/integration_test.dart';
import 'package:material_ui/material_ui.dart';

const server = String.fromEnvironment('HOMESMART_TEST_SERVER', defaultValue: 'https://127.0.0.1:8131');

void main() {
  final binding = IntegrationTestWidgetsFlutterBinding.ensureInitialized();
  final shots = <String, String>{};

  testWidgets('parcours : connexion, appareils, caméras, journal, compte', (tester) async {
    HttpOverrides.global = null;
    // Sur ordinateur : un écran de téléphone (411 × 868).
    if (!Platform.isAndroid && !Platform.isIOS) {
      tester.view.physicalSize = const Size(1080, 2280);
      tester.view.devicePixelRatio = 2.625;
      addTearDown(tester.view.reset);
    }
    final shotKey = GlobalKey();
    final client = HomeSmartClient(store: MemoryProfileStore(), clientName: 'HomeSmart Mobile (parcours)');
    await client.start();
    await tester.pumpWidget(RepaintBoundary(key: shotKey, child: HomeSmartApp(client: client, initialServer: server)));

    Future<void> wait(Duration d) async {
      final end = DateTime.now().add(d);
      while (DateTime.now().isBefore(end)) {
        await tester.pump(const Duration(milliseconds: 100));
      }
    }

    Future<void> waitFor(Finder f, {Duration timeout = const Duration(seconds: 30)}) async {
      final end = DateTime.now().add(timeout);
      while (f.evaluate().isEmpty) {
        if (DateTime.now().isAfter(end)) {
          final error = find.byKey(const Key('login-error')).evaluate().map((e) => (e.widget as Text).data).join();
          fail('pas trouvé : $f — lien ${client.state.phase.name} ${client.state.reason ?? ''} ${error.isEmpty ? '' : '— écran : $error'}');
        }
        await tester.pump(const Duration(milliseconds: 100));
      }
    }

    // Sur téléphone, le clavier ouvert par la saisie peut cacher le bouton : on le ferme et on
    // fait défiler jusqu'au bouton avant d'appuyer.
    Future<void> tapVisible(Finder f) async {
      FocusManager.instance.primaryFocus?.unfocus();
      await wait(const Duration(milliseconds: 800));
      await tester.ensureVisible(f);
      await tester.pump();
      await tester.tap(f);
    }

    Future<void> shot(String name) async {
      await tester.pump();
      final boundary = shotKey.currentContext!.findRenderObject()! as RenderRepaintBoundary;
      final image = await boundary.toImage(pixelRatio: tester.view.devicePixelRatio);
      final png = await image.toByteData(format: ui.ImageByteFormat.png);
      image.dispose();
      shots[name] = base64Encode(png!.buffer.asUint8List());
    }

    await waitFor(find.byKey(const Key('login')));
    await tester.enterText(find.byKey(const Key('user')), 'admin');
    await tester.enterText(find.byKey(const Key('password')), 'admin');
    await wait(const Duration(milliseconds: 600));
    await shot('1-connexion');

    await tapVisible(find.byKey(const Key('login')));
    await waitFor(find.byKey(const Key('trust')));
    await shot('2-empreinte');
    await tapVisible(find.byKey(const Key('trust')));

    await waitFor(find.byKey(const Key('devices-list')));
    await wait(const Duration(seconds: 2));
    expect(find.byKey(const Key('default-credentials')), findsOneWidget, reason: 'bandeau admin/admin');
    await shot('3-appareils');

    // Tuiles : une multiprise s'ouvre (un appui ne coupe jamais toutes ses sorties).
    final strip = client.devices.firstWhere((d) => d.outputs.length > 1 && d.online);
    await tester.tap(find.byKey(Key('device-${strip.id}')));
    await waitFor(find.byKey(const Key('device-sheet')));
    await wait(const Duration(milliseconds: 600));
    await shot('3-multiprise');
    await tester.tapAt(const Offset(200, 60));
    await wait(const Duration(milliseconds: 600));

    // Appareil d'une intégration (simulée) : un appui l'éteint, « … » ouvre toutes ses commandes.
    final list = find.descendant(of: find.byKey(const Key('devices-list')), matching: find.byType(Scrollable)).first;
    bool lampOn() => client.haDevices.firstWhere((d) => d.name == 'Ruban LED').lit;
    final lampId = client.haDevices.firstWhere((d) => d.name == 'Ruban LED').id;
    final lamp = find.byKey(Key('ha-$lampId'));
    await tester.scrollUntilVisible(lamp, 300, scrollable: list);
    await tester.ensureVisible(lamp);
    await wait(const Duration(milliseconds: 400));
    await shot('9-integration-tuile');
    final before = lampOn();
    await tester.tap(lamp);
    await wait(const Duration(seconds: 3));
    expect(lampOn(), !before, reason: 'l\'appui commande la lampe');
    await tester.tap(find.byKey(Key('ha-more-$lampId')));
    await waitFor(find.byKey(const Key('ha-device')));
    await wait(const Duration(seconds: 1));
    await shot('9-integration-appareil');
    await tester.scrollUntilVisible(find.text('Réglages de l\'appareil'), 300, scrollable: find.descendant(of: find.byKey(const Key('ha-device')), matching: find.byType(Scrollable)).first);
    await tester.ensureVisible(find.text('Réglages de l\'appareil'));
    await wait(const Duration(milliseconds: 400));
    await tester.tap(find.text('Réglages de l\'appareil'));
    await wait(const Duration(seconds: 1));
    await shot('9-integration-reglages');
    await tester.pageBack();
    await wait(const Duration(seconds: 1));
    await tester.pageBack();
    await wait(const Duration(seconds: 1));

    // Un chauffage : le serveur demande, on refuse, rien ne s'allume.
    final heater = client.haDevices.firstWhere((d) => d.name == 'Radiateur de la chambre');
    final heat = find.byKey(Key('ha-${heater.id}'));
    // Sa pièce est plus haut dans la liste que celle du ruban.
    await tester.scrollUntilVisible(heat, -300, scrollable: list);
    await tester.ensureVisible(heat);
    await wait(const Duration(milliseconds: 400));
    await tester.tap(heat);
    await waitFor(find.text('Annuler'));
    await shot('9-integration-question');
    await tester.tap(find.text('Annuler'));
    await wait(const Duration(seconds: 1));
    expect(client.haDevices.firstWhere((d) => d.id == heater.id).on, isFalse);

    // Réseau Zigbee (clé simulée) : ses appareils, puis un ajout.
    final zigbee = find.byKey(const Key('net-zigbee'));
    await tester.scrollUntilVisible(zigbee, 300, scrollable: list);
    await tester.ensureVisible(zigbee);
    await wait(const Duration(milliseconds: 400));
    await tester.tap(zigbee);
    await waitFor(find.byKey(const Key('net-pair')));
    await wait(const Duration(seconds: 1));
    await shot('9-reseau');
    await tester.tap(find.byKey(const Key('net-pair')));
    // Ouvert d'abord : la page montre encore le résultat d'un ajout précédent, s'il y en a eu un.
    await waitFor(find.byKey(const Key('net-stop')));
    await waitFor(find.textContaining('Prêt : Tuya'));
    await shot('9-reseau-ajout');
    await tester.tap(find.byKey(const Key('net-stop')));
    await waitFor(find.byKey(const Key('net-pair')));
    await tester.pageBack();
    await wait(const Duration(seconds: 1));

    // Les autres protocoles ; Matter ajoute avec un code.
    for (final name in ['zwave', 'mqtt', 'matter']) {
      final card = find.byKey(Key('net-$name'));
      await tester.scrollUntilVisible(card, 300, scrollable: list);
      await tester.ensureVisible(card);
      await wait(const Duration(milliseconds: 400));
      await tester.tap(card);
      await waitFor(find.byKey(const Key('net-pair')));
      await wait(const Duration(seconds: 1));
      await shot('9-reseau-$name');
      if (name == 'zwave') {
        final region = find.byKey(const Key('net-region'));
        await tester.ensureVisible(region);
        await wait(const Duration(milliseconds: 400));
        await tester.tap(region);
        await waitFor(find.text('Europe, longue portée'));
        await wait(const Duration(milliseconds: 600));
        await shot('9-reseau-zwave-region');
        await tester.tapAt(const Offset(40, 90));
        await wait(const Duration(milliseconds: 600));
      }
      if (name == 'matter') {
        await tester.enterText(find.byKey(const Key('net-code')), '3497-011-2332');
        await wait(const Duration(milliseconds: 300));
        await tester.tap(find.byKey(const Key('net-pair')));
        await waitFor(find.text('Ajouté'));
        await shot('9-reseau-matter-ajout');
      }
      await tester.pageBack();
      await wait(const Duration(seconds: 1));
    }

    // Ajout : recherche dans le catalogue, puis le formulaire de l'intégration.
    final integrations = find.byKey(const Key('ha-card'));
    await tester.scrollUntilVisible(integrations, 300, scrollable: list);
    await tester.ensureVisible(integrations);
    await wait(const Duration(milliseconds: 400));
    await tester.tap(integrations);
    await waitFor(find.byKey(const Key('ha-list')));
    await wait(const Duration(seconds: 1));
    await shot('9-integration-ajout');
    await tester.enterText(find.byKey(const Key('ha-search')), 'hue');
    await waitFor(find.byKey(const Key('ha-pick-hue')));
    await tapVisible(find.byKey(const Key('ha-pick-hue')));
    await waitFor(find.byKey(const Key('ha-next')));
    await wait(const Duration(milliseconds: 600));
    await shot('9-integration-formulaire');
    await tester.pageBack();
    await wait(const Duration(seconds: 1));
    await tester.pageBack();
    await wait(const Duration(seconds: 1));

    // Freebox (simulée) : au bas de la liste, sur sa page à elle.
    final box = find.byKey(const Key('freebox-card'));
    await tester.scrollUntilVisible(box, 400, scrollable: list);
    await tester.ensureVisible(box);
    await wait(const Duration(milliseconds: 400));
    await shot('3-appareils-bas');
    await tester.tap(box);
    await waitFor(find.byKey(const Key('freebox-wifi')));
    await wait(const Duration(seconds: 3));
    await shot('8-freebox');
    await tester.pageBack();
    await wait(const Duration(seconds: 1));

    await tester.tap(find.byKey(const Key('tab-cameras')));
    await waitFor(find.byKey(const Key('cameras-grid')));
    await wait(const Duration(seconds: 5));
    await shot('4-cameras');

    await tester.tap(find.descendant(of: find.byKey(const Key('cameras-grid')), matching: find.byType(InkWell)).first);
    await wait(const Duration(seconds: 5));
    await shot('5-camera');
    if (!Platform.isAndroid && !Platform.isIOS) {
      // Téléphone tourné : l'image seule, en plein écran.
      tester.view.physicalSize = const Size(2280, 1080);
      await wait(const Duration(seconds: 1));
      await shot('5-camera-paysage');
      tester.view.physicalSize = const Size(1080, 2280);
      await wait(const Duration(seconds: 1));
    }
    // Enregistrements gardés par HomeSmart : la journée, la relecture, les réglages.
    await tester.tap(find.byKey(const Key('recordings')));
    await waitFor(find.byIcon(Icons.ios_share_rounded));
    await tester.tap(find.byKey(const Key('play')));
    await waitFor(find.byIcon(Icons.pause_rounded));
    await wait(const Duration(seconds: 2));
    await shot('5-enregistrements');
    await tester.tap(find.byKey(const Key('record-settings')));
    await waitFor(find.byKey(const Key('limit')));
    await wait(const Duration(milliseconds: 800));
    await shot('5-enregistrements-reglages');
    await tester.tapAt(const Offset(20, 60));
    await wait(const Duration(milliseconds: 800));
    await tester.pageBack();
    await tester.pump(const Duration(milliseconds: 600));
    await tester.pageBack();
    await wait(const Duration(seconds: 1));

    await tester.tap(find.byKey(const Key('tab-journal')));
    await waitFor(find.byKey(const Key('journal-list')));
    await wait(const Duration(seconds: 1));
    await shot('6-journal');

    await tester.tap(find.byKey(const Key('tab-account')));
    await wait(const Duration(seconds: 1));
    await shot('7-compte');

    await client.logout();
    await wait(const Duration(seconds: 1));
    expect(find.byKey(const Key('login')), findsOneWidget, reason: 'retour à l\'écran de connexion');
    client.dispose();
    binding.reportData = {'screenshots': shots};
  });
}
