/// Essai contre un vrai serveur HomeSmart de démonstration :
///
///   homesmart-server --data DOSSIER_VIDE run --demo --listen 127.0.0.1:8131
///   HOMESMART_TEST_SERVER=https://127.0.0.1:8131 flutter test test/server_test.dart
///
/// Sans `HOMESMART_TEST_SERVER`, l'essai est sauté.
library;

import 'dart:convert';
import 'dart:io';

import 'package:crypto/crypto.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:homesmart_mobile/api/client.dart';
import 'package:homesmart_mobile/api/models.dart';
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

/// Code TOTP (RFC 6238 : HMAC-SHA1, 6 chiffres, 30 s) d'un secret base32, au pas `now + delta`.
String totp(String secret, int delta) {
  const alphabet = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ234567';
  final key = <int>[];
  var buf = 0, bits = 0;
  for (final c in secret.toUpperCase().split('')) {
    buf = (buf << 5) | alphabet.indexOf(c);
    bits += 5;
    if (bits >= 8) {
      bits -= 8;
      key.add((buf >> bits) & 0xff);
    }
  }
  final step = DateTime.now().millisecondsSinceEpoch ~/ 30000 + delta;
  final msg = [for (var i = 7; i >= 0; i--) (step >> (8 * i)) & 0xff];
  final h = Hmac(sha1, key).convert(msg).bytes;
  final off = h.last & 0x0f;
  final n = ((h[off] & 0x7f) << 24) | (h[off + 1] << 16) | (h[off + 2] << 8) | h[off + 3];
  return (n % 1000000).toString().padLeft(6, '0');
}

/// Page web d'administration du serveur (session par cookie), pour régler ce que l'app ne règle pas.
class WebAdmin {
  WebAdmin(this.base) : http = HttpClient()..badCertificateCallback = ((_, _, _) => true);
  final String base;
  final HttpClient http;
  String? cookie;

  Future<Map<String, Object?>> post(String path, Map<String, Object?> body) async {
    final req = await http.postUrl(Uri.parse('$base$path'));
    req.headers
      ..set('X-HomeSmart', '1')
      ..contentType = ContentType.json;
    if (cookie != null) {
      req.headers.set(HttpHeaders.cookieHeader, cookie!);
    }
    req.write(jsonEncode(body));
    final res = await req.close();
    final set = res.cookies.where((c) => c.name == '__Host-hs_session');
    if (set.isNotEmpty) {
      cookie = '__Host-hs_session=${set.first.value}';
    }
    final data = jsonDecode(await res.transform(utf8.decoder).join()) as Map<String, Object?>;
    if (res.statusCode != 200) {
      fail('$path : ${res.statusCode} ${data['error']}');
    }
    return data;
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

    // Freebox (simulée par le serveur de démo) : associée, lue, Wi-Fi coupé puis rallumé, au journal.
    await until('Freebox associée', () => client.freeboxPaired);
    var box = const FreeboxInfo();
    Future<void> read() async => box = FreeboxInfo.fromJson(await client.call('freebox'));
    for (var i = 0; i < 40 && !(box.online && box.wifi != null && box.devicesActive > 0); i++) {
      await read();
      await Future<void>.delayed(const Duration(milliseconds: 250));
    }
    expect((box.online, box.up, box.canChange, box.wifi), (true, true, true, true));
    expect(LanDevice.list(await client.call('freebox_devices')).where((d) => d.active), hasLength(box.devicesActive));
    await client.call('freebox_wifi', [false]);
    await read();
    expect(box.wifi, isFalse);
    await client.call('freebox_wifi', [true]);
    await until('Wi-Fi coupé au journal, avec son auteur',
        () => client.journal.any((e) => e.deviceName == 'Freebox' && e.message.contains('Wi-Fi coupé') && e.by.contains('HomeSmart Mobile (essai)')),
        timeout: const Duration(seconds: 10));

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

  test('double authentification : activée par la page web, demandée par l\'app', () async {
    HttpOverrides.global = null;
    final web = WebAdmin(server!);
    addTearDown(() => web.http.close(force: true));
    await web.post('/api/auth/login', {'user': 'admin', 'password': 'admin'});
    final secret = (await web.post('/api/auth/mfa/start', {'password': 'admin'}))['secret'] as String;
    final recovery = ((await web.post('/api/auth/mfa/confirm', {'code': totp(secret, 0)}))['recovery'] as List).cast<String>();
    expect(recovery, hasLength(10));
    // Quoi qu'il arrive, le serveur de démonstration retrouve son état (les essais suivants).
    addTearDown(() => web.post('/api/auth/mfa/disable', {'password': 'admin', 'code': recovery.first}));

    final client = HomeSmartClient(store: MemoryProfileStore(), clientName: 'HomeSmart Mobile (code)');
    addTearDown(client.dispose);
    await client.start();
    await client.login(server: server, user: 'admin', password: 'admin', remember: false);
    await until('certificat inconnu', () => client.state.phase == LinkPhase.untrusted);
    await client.trust(client.state.fingerprint!);
    await until('code demandé', () => client.state.phase == LinkPhase.needCode);
    expect(client.state.reason, isNull);
    client.submitCode('000000');
    await until('code faux signalé', () => client.state.phase == LinkPhase.needCode && client.state.reason != null);
    client.submitCode(totp(secret, 1));
    await until('en ligne avec le code', () => client.online);
    expect(client.welcome!.mfa, isTrue);
    await client.logout();
  }, skip: server == null ? 'HOMESMART_TEST_SERVER absent' : false, timeout: const Timeout(Duration(minutes: 2)));
}
