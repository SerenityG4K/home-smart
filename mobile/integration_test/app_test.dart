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

    // Freebox (simulée) : au bas de la liste, sur sa page à elle.
    final box = find.byKey(const Key('freebox-card'));
    await tester.scrollUntilVisible(box, 400, scrollable: find.descendant(of: find.byKey(const Key('devices-list')), matching: find.byType(Scrollable)).first);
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
