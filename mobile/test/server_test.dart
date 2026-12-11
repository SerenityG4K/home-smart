/// Essai contre un vrai serveur HomeSmart de démonstration :
///
///   homesmart-server --data DOSSIER_VIDE run --demo --listen 127.0.0.1:8131
///   HOMESMART_TEST_SERVER=https://127.0.0.1:8131 flutter test test/server_test.dart
///
/// Sans `HOMESMART_TEST_SERVER`, l'essai est sauté.
library;

import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:homesmart_mobile/api/client.dart';
import 'package:homesmart_mobile/api/profile.dart';
import 'package:homesmart_mobile/api/protocol.dart';

Future<void> until(String what, bool Function() ok, {Duration timeout = const Duration(seconds: 20)}) async {
  final end = DateTime.now().add(timeout);
  while (!ok()) {
    if (DateTime.now().isAfter(end)) {
      fail('délai dépassé : $what');
    }
    await Future<void>.delayed(const Duration(milliseconds: 50));
  }
}

void main() {
  final server = Platform.environment['HOMESMART_TEST_SERVER'];

  test('connexion, appareils, journal, caméra, capture, déconnexion', () async {
    // Le cadre de test bloque HTTP par défaut : ici, on parle à un vrai serveur.
    HttpOverrides.global = null;
    final store = MemoryProfileStore();
    final client = HomeSmartClient(store: store, clientName: 'HomeSmart Mobile (essai)', pollEvery: const Duration(milliseconds: 300));
    addTearDown(client.dispose);
    await client.start();
    expect(client.state.phase, LinkPhase.loggedOut);

    // Première connexion : certificat inconnu, empreinte à comparer, puis acceptée.
    await client.login(server: server!, user: 'admin', password: 'admin', remember: true);
    await until('certificat inconnu', () => client.state.phase == LinkPhase.untrusted);
    final fp = client.state.fingerprint!;
    expect(fp.split(':'), hasLength(32));
    await client.trust(fp);
    await until('en ligne', () => client.online);
    expect(client.welcome!.defaultCredentials, isTrue, reason: 'admin/admin : bandeau rouge');
    expect(await store.loadToken(), isNotNull, reason: '« Rester connecté » : jeton gardé');

    // Appareils déjà interprétés par le serveur.
    await until('appareils', () => client.devicesLoaded && client.devices.isNotEmpty);
    final plug = client.devices.firstWhere((d) => d.kind == 'plug' && d.outputs.length == 1 && !d.powersPc && !d.confirmOn && d.online);
    final was = plug.outputs.single.on;
    await client.power(plug.id, !was, plug.outputs.single.dp);
    await until('prise basculée', () => client.devices.firstWhere((d) => d.id == plug.id).outputs.single.on == !was);

    // L'action est au journal, avec son auteur.
    await until('journal', () => client.journalLoaded);
    await until('action notée avec son auteur', () => client.journal.any((e) => e.by.contains('HomeSmart Mobile (essai)') && e.deviceName == plug.name), timeout: const Duration(seconds: 10));
    await client.power(plug.id, was, plug.outputs.single.dp);

    // Image d'une caméra, réduite à la largeur demandée.
    await until('caméras', () => client.camerasLoaded && client.cameras.isNotEmpty);
    final cam = client.cameras.first;
    final frame = client.frames.firstWhere((f) => f.cam == cam.id).timeout(const Duration(seconds: 30));
    client.setWatch('essai', [WatchCam(cam.id, maxWidth: 320)]);
    final f = await frame;
    client.ackFrame(cam.id);
    expect(f.width, lessThanOrEqualTo(320));
    expect(f.jpeg.sublist(0, 2), [0xff, 0xd8], reason: 'JPEG');
    client.setWatch('essai', const []);

    // Capture prise par le serveur, téléchargée.
    final dir = await Directory.systemTemp.createTemp('homesmart-test');
    addTearDown(() => dir.delete(recursive: true));
    final shot = await client.snapshot(cam.id, dir);
    final bytes = await shot.readAsBytes();
    expect(bytes.length, greaterThan(1000));
    expect(bytes.sublist(0, 2), anyOf(equals([0xff, 0xd8]), equals([0x89, 0x50])), reason: 'image JPEG ou PNG');
    expect(bytes.length, await shot.length());

    // Une mauvaise méthode est refusée proprement.
    expect(client.call('nexiste_pas'), throwsA(isA<CallError>()));

    // Reprise par jeton (comme au redémarrage de l'app), sans mot de passe.
    final again = HomeSmartClient(store: store, clientName: 'HomeSmart Mobile (essai 2)');
    addTearDown(again.dispose);
    await again.start();
    await until('reprise par jeton', () => again.online);
    expect(again.welcome!.user, 'admin');

    // Déconnexion : jeton révoqué et effacé.
    await client.logout();
    expect(client.state.phase, LinkPhase.loggedOut);
    expect(await store.loadToken(), isNull);
  }, skip: server == null ? 'HOMESMART_TEST_SERVER absent' : false, timeout: const Timeout(Duration(minutes: 2)));
}
