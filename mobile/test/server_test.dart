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
import 'package:homesmart_mobile/api/ha.dart';
import 'package:homesmart_mobile/api/models.dart';
import 'package:homesmart_mobile/api/native.dart';
import 'package:homesmart_mobile/api/profile.dart';
import 'package:homesmart_mobile/api/protocol.dart';
import 'package:homesmart_mobile/api/recording.dart';
import 'package:homesmart_mobile/platform/platform_io.dart' show downloadsDir;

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
    downloadsDir = dir;
    addTearDown(() => downloadsDir = null);
    final shot = await client.snapshot(cam.id);
    final bytes = await shot.read();
    expect(bytes.length, greaterThan(1000));
    expect(bytes.sublist(0, 2), anyOf(equals([0xff, 0xd8]), equals([0x89, 0x50])), reason: 'image JPEG ou PNG');
    expect(shot.name, endsWith(bytes.first == 0xff ? '.jpg' : '.png'));

    // Enregistrements gardés par HomeSmart : la caméra « Salon » de la démo enregistre en continu.
    CameraInfo salon() => client.cameras.firstWhere((c) => c.name == 'Salon');
    await until('enregistre', () => salon().rec.recording);
    final now = DateTime.now(), today = DateTime(now.year, now.month, now.day);
    var clips = <Clip>[];
    for (var i = 0; i < 60 && (clips.isEmpty || clips.last.secs < 4); i++) {
      clips = await client.recordingDay(salon().id, today);
      await Future<void>.delayed(const Duration(milliseconds: 250));
    }
    expect(clips.last.secs, greaterThanOrEqualTo(4));
    expect(await client.recordingDays(salon().id, [today, today.subtract(const Duration(days: 3))]), {today});
    expect(await client.recordingThumbnail(salon().id, clips.first.start, 160, 90), isNotNull);
    final replay = client.frames.firstWhere((f) => f.cam == salon().id && f.playback).timeout(const Duration(seconds: 20));
    client.setWatch('essai', [WatchCam(salon().id, maxWidth: 320, playback: true)]);
    await client.playRecording(salon().id, clips.first.start, clips.first.start.add(const Duration(seconds: 3)));
    expect((await replay).width, lessThanOrEqualTo(320));
    client.ackFrame(salon().id, playback: true);
    expect((await client.playback(salon().id)).position!.difference(clips.first.start).inSeconds, lessThan(4));
    await client.stopPlayback(salon().id);
    client.setWatch('essai', const []);
    await client.exportRecording(salon().id, clips.first.start, clips.first.start.add(const Duration(seconds: 3)));
    var export = await client.playback(salon().id);
    for (var i = 0; i < 80 && export.exporting; i++) {
      await Future<void>.delayed(const Duration(milliseconds: 250));
      export = await client.playback(salon().id);
    }
    expect(export.exportDone, isNotNull, reason: export.exportError);
    final video = await client.download(export.exportDone!, 'exports');
    expect(String.fromCharCodes((await video.read()).sublist(4, 8)), 'ftyp');
    // Réglages : place commune, et caméra arrêtée puis remise en route.
    final place = await client.recording();
    expect((place.limitGb, place.used > 0, place.perCamera.keys.single), (1, true, salon().id));
    expect(client.setRecording({...place.settings, 'limit_gb': 0}), throwsA(isA<CallError>()));
    await client.setCameraRecord(salon().id, salon().rec.withValue('mode', 'off'));
    await until('arrêtée', () => salon().rec.mode == RecordMode.off && salon().rec.state == 'off');
    await client.setCameraRecord(salon().id, salon().rec.withValue('mode', 'continuous'));
    await until('repartie', () => salon().rec.recording);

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

    // Intégrations Home Assistant (simulées) : commande, protection du chauffage, ajout par formulaire.
    await until('appareils des intégrations', () => client.ha.state == 'ready' && client.haDevices.length >= 3);
    HaDevice named(String name) => client.haDevices.firstWhere((d) => d.name == name);
    final lamp = named('Ruban LED');
    final level = lamp.mainEntity!.control('brightness')!;
    final other = level.value == 45 ? 55 : 45;
    expect(await client.haSet(lamp.id, lamp.main!, 'brightness', other), isNull);
    await until('luminosité', () => named('Ruban LED').summary == '$other %');
    await until('commande au journal', () => client.journal.any((e) => e.message == 'Luminosité : $other %' && e.by.contains('HomeSmart Mobile (essai)')), timeout: const Duration(seconds: 10));
    final heater = named('Radiateur de la chambre');
    expect(await client.haPower(heater.id, true), contains('Allumer'), reason: 'le serveur pose la question au lieu d\'agir');
    expect(named('Radiateur de la chambre').on, isFalse);
    var form = await client.haOpen({'kind': 'add', 'domain': 'hue'});
    expect((form.kind, form.fields.first.key), ('form', 'host'));
    form = await client.haNext(form.flow, {'host': '192.168.1.23'});
    if (form.kind == 'progress') {
      form = await client.haNext(form.flow, null);
    }
    expect(form.kind, 'done');
    await until('ajoutée', () => client.haDevices.any((d) => d.entry == form.entry));
    await client.call('ha_remove_entry', [form.entry]);
    await until('retirée', () => client.haDevices.every((d) => d.entry != form.entry));
    // Mise à jour du module (simulée) : proposée, installée à côté, puis défaite.
    final old = client.ha.version;
    expect((client.ha.update.offered, client.ha.update.previous), (true, null));
    final next = client.ha.update.version!;
    await client.call('ha_update', [next, false]);
    await until('mise à jour en cours', () => client.ha.update.running);
    expect(client.haDevices, isNotEmpty, reason: 'l\'ancienne version sert encore');
    await until('à jour', () => !client.ha.update.running && client.ha.version!.startsWith(next), timeout: const Duration(seconds: 40));
    expect((client.ha.update.offered, client.ha.update.error, old!.startsWith(client.ha.update.previous!)), (false, null, true));
    await client.call('ha_rollback');
    await until('revenu', () => !client.ha.update.running && client.ha.version == old && client.ha.state == 'ready', timeout: const Duration(seconds: 20));
    expect((client.ha.update.refused, client.ha.update.offered, client.ha.update.previous), (true, false, null));
    await until('appareils revenus', () => client.haDevices.length >= 3 && client.haDevices.where((d) => d.id.startsWith('ha-')).every((d) => d.online));

    // Réseau Zigbee (clé simulée) : commande, puis une prise ajoutée et retirée.
    NetView zigbee() => client.nets.firstWhere((n) => n.protocol == Protocol.zigbee);
    await until('réseau Zigbee', () => client.nets.isNotEmpty && zigbee().state == 'ready' && zigbee().devices >= 6);
    final reading = named('Lampe de lecture');
    expect(Protocol.of(reading.id), Protocol.zigbee);
    expect(await client.haSet(reading.id, reading.main!, 'brightness', 35), isNull);
    await until('luminosité relue', () => shown(named('Lampe de lecture').mainEntity!.control('brightness')!.value) == '35');
    await client.call('native_pair', ['zigbee', 60, '']);
    await until('prise ajoutée', () => zigbee().pairing.found.any((f) => f.done && f.name == 'Prise'));
    final added = zigbee().pairing.found.firstWhere((f) => f.name == 'Prise').device;
    await client.call('native_pair', ['zigbee', 0, '']);
    await client.call('native_forget', [added, false]);
    await until('prise retirée', () => client.haDevices.every((d) => d.id != added));

    // Matter (maison simulée) : un code illisible est refusé, le bon ajoute l'appareil ; un pont part avec les siens.
    // La région radio de la clé Z-Wave : elle redémarre, ses appareils restent.
    NetView zwave() => client.nets.firstWhere((n) => n.protocol == Protocol.zwave);
    await until('réseau Z-Wave', () => zwave().state == 'ready' && zwave().devices == 4);
    expect((zwave().region, zwave().regions.length), ('Europe', 12));
    await client.call('native_region', ['zwave', 'Europe, longue portée']);
    await until('région changée', () => zwave().region == 'Europe, longue portée');
    expect(zwave().devices, 4);

    NetView matter() => client.nets.firstWhere((n) => n.protocol == Protocol.matter);
    await until('réseau Matter', () => matter().state == 'ready' && matter().devices >= 6);
    expect(client.call('native_pair', ['matter', 60, '123']), throwsA(isA<CallError>()));
    await client.call('native_pair', ['matter', 60, '3497-011-2332']);
    await until('détecteur ajouté', () => matter().pairing.found.any((f) => f.done && f.device.isNotEmpty));
    final detector = matter().pairing.found.single.device;
    expect(client.haDevices.firstWhere((d) => d.id == detector).online, isTrue);
    await client.call('native_forget', [detector, false]);
    await until('détecteur retiré', () => client.haDevices.every((d) => d.id != detector));
    final bridge = named('Pont du salon').id;
    expect(client.haDevices.where((d) => Protocol.bridgeOf(d.id) == bridge), hasLength(3));
    await client.call('native_forget', [bridge, false]);
    await until('pont retiré', () => client.haDevices.every((d) => d.id != bridge && Protocol.bridgeOf(d.id) != bridge));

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
