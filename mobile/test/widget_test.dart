import 'dart:convert';
import 'dart:typed_data';

import 'package:flutter_test/flutter_test.dart';
import 'package:homesmart_mobile/api/connection.dart';
import 'package:homesmart_mobile/api/ha.dart';
import 'package:homesmart_mobile/api/models.dart';
import 'package:homesmart_mobile/api/native.dart';
import 'package:homesmart_mobile/api/protocol.dart';
import 'package:homesmart_mobile/api/recording.dart';
import 'package:homesmart_mobile/ui/freebox_page.dart';
import 'package:homesmart_mobile/ui/ha_form.dart';
import 'package:homesmart_mobile/ui/recordings_page.dart';
import 'package:homesmart_mobile/ui/theme.dart';
import 'package:material_ui/material_ui.dart';

Uint8List _camMsg(int kind, String cam, List<int> rest) => Uint8List.fromList([kind, utf8.encode(cam).length, ...utf8.encode(cam), ...rest]);

List<int> _le(int value, int bytes) => [for (var i = 0; i < bytes; i++) (value >> (8 * i)) & 0xff];

void main() {
  group('adresse du serveur (mêmes règles que le client de bureau)', () {
    test('formes acceptées', () {
      expect(Endpoint.parse('192.168.1.10'), const Endpoint('192.168.1.10', 8130));
      expect(Endpoint.parse('https://maison.exemple.fr'), const Endpoint('maison.exemple.fr', 443));
      expect(Endpoint.parse('https://maison.exemple.fr:8443/').port, 8443);
      expect(Endpoint.parse('maison.exemple.fr:443').port, 443);
      expect(Endpoint.parse('https://[::1]:8130'), const Endpoint('::1', 8130));
      expect(Endpoint.parse('https://[::1]:8130').wsUri.toString(), 'wss://[::1]:8130/api/ws');
      expect(Endpoint.parse('  192.168.1.10:8131 ').wsUri.toString(), 'wss://192.168.1.10:8131/api/ws');
      expect(const Endpoint('192.168.1.10', 8130).display, 'https://192.168.1.10:8130');
    });

    test('HTTP en clair refusé', () {
      expect(() => Endpoint.parse('http://192.168.1.10:8130'), throwsA(isA<EndpointError>()));
      expect(() => Endpoint.parse('ws://192.168.1.10'), throwsA(isA<EndpointError>()));
      expect(() => Endpoint.parse(''), throwsA(isA<EndpointError>()));
    });
  });

  test('empreinte au format du serveur', () {
    // SHA-256 de « abc ».
    expect(fingerprintOf(utf8.encode('abc')), 'BA:78:16:BF:8F:01:CF:EA:41:41:40:DE:5D:AE:22:23:B0:03:61:A3:96:17:7A:9C:B4:10:FF:61:F2:00:15:AD');
  });

  group('certificat (règle de conn.rs)', () {
    test('inconnu, accepté, changé', () {
      expect(acceptCertificate('AA', null), isFalse);
      expect(acceptCertificate('AA', 'AA'), isTrue);
      expect(acceptCertificate('BB', 'AA'), isFalse);
      expect(certificateFailure(null, 'AA'), isNull, reason: 'certificat d\'autorité : rien de vu');
      expect(certificateFailure('AA', null), isA<UntrustedFailure>().having((f) => f.fingerprint, 'empreinte', 'AA'));
      expect(certificateFailure('BB', 'AA'), isA<ChangedFailure>().having((f) => (f.expected, f.seen), 'empreintes', ('AA', 'BB')));
    });
  });

  group('messages binaires', () {
    test('image', () {
      final b = _camMsg(BinaryKind.liveFrame, 'cam-1', [..._le(7, 8), ..._le(640, 2), ..._le(360, 2), 0xff, 0xd8]);
      final f = CameraFrame.parse(b)!;
      expect((f.cam, f.playback, f.seq, f.width, f.height), ('cam-1', false, 7, 640, 360));
      expect(f.jpeg, [0xff, 0xd8]);
      expect(CameraFrame.parse(Uint8List.fromList([1, 10, 97])), isNull);
    });

    test('son', () {
      final a = AudioChunk.parse(_camMsg(BinaryKind.liveAudio, 'cam-1', [..._le(16000, 4), 1, 0, 2, 0]))!;
      expect((a.cam, a.rate, a.pcm.length), ('cam-1', 16000, 4));
    });

    test('morceau de fichier', () {
      final c = FileChunk.parse(Uint8List.fromList([BinaryKind.fileChunk, ..._le(42, 8), ..._le(1000, 8), 1, 2, 3]))!;
      expect((c.transfer, c.offset), (42, 1000));
      expect(c.data, [1, 2, 3]);
    });
  });

  test('messages texte', () {
    expect(jsonEncode(ClientMsg.login('admin', 'x', 'HomeSmart Mobile', true)), contains('"t":"login"'));
    expect(ClientMsg.login('admin', 'x', 'HomeSmart Mobile', true).containsKey('code'), isFalse);
    expect(ClientMsg.login('admin', 'x', 'HomeSmart Mobile', true, code: '123456')['code'], '123456');
    expect(Welcome.fromJson({'user': 'admin', 'mfa': true}).mfa, isTrue);
    expect(Welcome.fromJson({'user': 'admin'}).mfa, isFalse, reason: 'serveur plus ancien');
    expect(ClientMsg.watch([const WatchCam('c', maxWidth: 480)]), {
      't': 'watch',
      'cams': [
        {'id': 'c', 'playback': false, 'max_width': 480, 'want': 'sub'},
      ],
    });
  });

  test('appareil interprété par le serveur (devices_brief)', () {
    final d = DeviceBrief.fromJson((jsonDecode('''{"id":"d1","name":"Chauffage","room":"Bureau","kind":"plug","kind_label":"Prise","online":true,"error":null,
      "summary":"125,3 W","on":true,"outputs":[{"dp":"1","label":"Marche","on":true}],"power_w":125.3,"current_a":0.545,"voltage_v":230.1,"today_wh":812.0,
      "brightness":null,"cover":null,"countdown_left":null,"on_for_s":60,"faults":[],"powers_pc":false,"confirm_on":true}''') as Map).cast<String, Object?>());
    expect((d.name, d.kind, d.outputs.single.dp, d.powerW, d.todayWh, d.confirmOn), ('Chauffage', 'plug', '1', 125.3, 812.0, true));
  });

  test('Freebox : lecture du serveur, débits et phrase d\'état', () {
    final f = FreeboxInfo.fromJson(jsonDecode('''{"paired":true,"online":true,"model":"Freebox v9 (r1)","connection":{"up":true,"state":"up","media":"ftth",
      "rate_down":10525000,"rate_up":9000,"bandwidth_down":8000000000,"bandwidth_up":8000000000,"bytes_down":1,"bytes_up":1},
      "wifi":{"enabled":true,"planned_off":false},"rights":{"settings":false,"calls":true},"devices_active":9,"devices_known":14,"missed_calls":2}'''));
    expect((f.online, f.up, f.wifi, f.canChange, f.devicesActive, f.missedCalls), (true, true, true, false, 9, 2));
    expect((bitrate(f.rateDown), bitrate(f.rateUp)), ('84,2 Mbit/s', '72 kbit/s'));
    expect(freeboxSentence(f), 'Connectée à Internet');
    expect(freeboxSentence(FreeboxInfo.fromJson(null)), 'Ne répond pas');
    expect(LanDevice.list(jsonDecode('[{"id":"a","name":"PC","kind":"workstation","vendor":"","mac":"02:00:00:00:00:01","active":true}]')).single.ip, '');
  });

  group('intégrations Home Assistant', () {
    test('appareil lu, commandes rangées par usage', () {
      final d = HaDevice.fromJson((jsonDecode('''{"id":"ha-1","entry":"e","domain":"wled","integration":"WLED","name":"Ruban","online":true,"main":"light.r","kind":"light",
        "summary":"60 %","on":true,"room":"Salon","confirm_on":false,"confirm_off":false,"hidden":false,"entities":[
        {"id":"light.r","kind":"light","name":"Lumière","ok":true,"state":"on","controls":[{"key":"on","type":"switch","label":"Allumé","value":true},{"key":"brightness","type":"range","label":"Luminosité","value":60,"min":1,"max":100,"unit":"%"}]},
        {"id":"number.v","kind":"number","name":"Vitesse","cat":"config","ok":true,"controls":[{"key":"value","type":"range","label":"Valeur","value":128,"min":0,"max":255}]},
        {"id":"sensor.c","kind":"sensor","name":"Courant","cat":"diagnostic","ok":true,"text":"0,4 A"},
        {"id":"sensor.w","kind":"sensor","name":"Wi-Fi","cat":"diagnostic","disabled":true}]}''') as Map).cast<String, Object?>());
      expect((d.lit, d.canSwitch, d.others.length, d.settings.single.name, d.measures.single.text), (true, true, 0, 'Vitesse', '0,4 A'));
      expect(d.mainEntity!.control('brightness')!.unit, '%');
    });

    test('recherche sans accents, la plus proche d\'abord', () {
      const all = [HaIntegration(domain: 'met', name: 'Météo'), HaIntegration(domain: 'hue_ble', name: 'Philips Hue BLE', brand: 'Philips'), HaIntegration(domain: 'hue', name: 'Hue', brand: 'Philips')];
      expect(search(all, 'hue').map((i) => i.domain), ['hue', 'hue_ble']);
      expect(search(all, 'METEO').map((i) => i.domain), ['met']);
      expect(const HaIntegration(domain: 'x', name: 'X', browser: true).note, contains('pas possible'));
    });

    test('champs obligatoires, sections comprises', () {
      final fields = HaField.list(jsonDecode('[{"key":"host","label":"Adresse","kind":"text","required":true},{"key":"ssl","label":"SSL","kind":"bool","value":true},{"key":"plus","label":"Plus","kind":"section","fields":[{"key":"port","label":"Port","kind":"number","value":80}]}]'));
      final draft = HaField.initial(fields);
      expect(draft, {'ssl': true, 'plus': {'port': 80}});
      expect(HaField.missing(fields, draft)!.key, 'host');
      draft['host'] = '192.168.1.9';
      expect(HaField.missing(fields, draft), isNull);
      expect((parseNumber('12,5'), parseNumber(' 1 200 '), parseNumber('abc')), (12.5, 1200.0, null));
    });

    testWidgets('un mot de passe déjà enregistré ne change que s\'il est remplacé', (tester) async {
      final fields = HaField.list([
        {'key': 'host', 'label': 'Adresse', 'kind': 'text', 'required': true, 'value': '192.168.1.9'},
        {'key': 'password', 'label': 'Mot de passe', 'kind': 'text', 'secret': true, 'required': true, 'value': mask},
      ]);
      final draft = HaField.initial(fields);
      await tester.pumpWidget(MaterialApp(home: Scaffold(body: HaFields(fields: fields, draft: draft))));
      final password = find.byKey(const Key('field-password'));
      await tester.tap(password);
      await tester.pump();
      expect(draft.containsKey('password'), isFalse, reason: 'vidé dès qu\'on y entre');
      await tester.tap(find.byKey(const Key('field-host')));
      await tester.pump();
      expect(draft['password'], mask, reason: 'laissé vide : inchangé');
      await tester.enterText(find.descendant(of: password, matching: find.byType(EditableText)), 'nouveau');
      await tester.pump();
      expect(draft['password'], 'nouveau');
    });
  });

  test('réseaux natifs : état, ajout en cours, protocole inconnu ignoré', () {
    final nets = NetView.list(jsonDecode('''[
      {"protocol":"zigbee","state":"ready","port":"COM3","info":[{"label":"Canal","text":"15"}],"devices":2,
       "pairing":{"left":42,"found":[{"device":"zb-1","name":"Prise","step":"Prêt : Tuya TS011F","done":true}],"ask":{"text":"Code ?","kind":"text","hint":"5 chiffres"}}},
      {"protocol":"plus_tard","state":"absent"}]'''));
    expect(nets, hasLength(1));
    final z = nets.single;
    expect((z.protocol, z.state, z.devices, z.info.single), (Protocol.zigbee, 'ready', 2, ('Canal', '15')));
    expect((z.pairing.left, z.pairing.found.single.done, z.pairing.question), (42, true, 'Code ?'));
    expect((Protocol.of('zb-1'), Protocol.of('ha-1')), (Protocol.zigbee, null));
    expect((Protocol.bridgeOf('mt-51a70003-4'), Protocol.bridgeOf('mt-51a70003'), Protocol.bridgeOf('mq-a-b')), ('mt-51a70003', null, null));
  });

  test('enregistrements : réglages, place, séquences', () {
    final rec = RecordInfo.fromJson({
      'config': {'mode': 'event', 'quality': 'sub', 'audio': false, 'before_s': 5, 'after_s': 15},
      'state': 'watching',
    });
    expect((rec.mode, rec.hd, rec.audio, rec.recording), (RecordMode.event, false, false, false));
    expect(rec.withValue('quality', 'main'), {'mode': 'event', 'quality': 'main', 'audio': false, 'before_s': 5, 'after_s': 15}, reason: 'le reste ne change pas');
    // Serveur plus ancien : rien sur l'enregistrement.
    expect(RecordInfo.fromJson(null).mode, RecordMode.off);
    final place = RecordingInfo.fromJson({
      'settings': {'limit_gb': 20}, 'folder': '/var/lib/homesmart/footage', 'used': 12400000000, 'free': 80000000000, 'days': 6.2,
      'cameras': [{'folder': 'cam-a', 'camera': 'cam-a', 'name': 'Salon', 'bytes': 12400000000}, {'folder': 'vieille', 'camera': null, 'name': 'vieille', 'bytes': 5}],
    });
    expect(place.summary, '12,4 Go sur 20 Go, de quoi garder environ 6 jours');
    expect(place.perCamera, {'cam-a': (12400000000, 'cam-a')});
    final clips = Clip.listOf({'clips': [{'start': '2026-12-20T10:00:00Z', 'end': '2026-12-20T10:05:00Z'}, {'start': 'illisible'}]});
    expect((clips.single.secs, clips.single.contains(DateTime.utc(2026, 12, 20, 10, 4))), (300, true));
    expect((dayLabel(DateTime(2026, 12, 27), DateTime(2026, 12, 27)), dayLabel(DateTime(2026, 12, 26), DateTime(2026, 12, 27)), dayLabel(DateTime(2026, 12, 20), DateTime(2026, 12, 27))), ('Aujourd\'hui', 'Hier', 'dim. 20'));
  });

  test('une barre de progression se distingue de sa piste', () {
    final t = buildTheme().progressIndicatorTheme;
    expect(t.linearTrackColor, isNotNull);
    expect(t.linearTrackColor, isNot(t.color));
  });

  testWidgets('la frise d\'une journée relit à l\'heure touchée', (tester) async {
    DateTime? asked;
    final day = DateTime(2026, 12, 20);
    await tester.pumpWidget(MaterialApp(home: Center(child: SizedBox(width: 240, child: DayBar(date: day, clips: [Clip(DateTime(2026, 12, 20, 6), DateTime(2026, 12, 20, 12))], position: DateTime(2026, 12, 20, 7), onSeek: (t) => asked = t)))));
    await tester.tapAt(tester.getTopLeft(find.byType(DayBar)) + const Offset(100, 10));
    expect(asked, DateTime(2026, 12, 20, 10));
  });

  test('journal (journal_sync)', () {
    final delta = JournalDelta.fromJson((jsonDecode('''{"reset":true,"last_id":9,"len":2,"entries":[
      [9,{"at":"2026-12-11T10:22:33+01:00","level":"Warning","source":"User","device":"d1","device_name":"Chauffage","message":"Allumé","pid":1,"by":"admin · 192.168.1.20 · HomeSmart Mobile (Galaxy)"}],
      [8,{"at":"2026-12-11T10:20:00+01:00","level":"Info","source":"System","message":"Démarré","pid":1}]]}''') as Map).cast<String, Object?>());
    expect(delta.lastId, 9);
    expect(delta.entries.map((e) => e.id), [9, 8]);
    expect(delta.entries.first.who, startsWith('admin · '));
    expect(delta.entries.last.who, 'Système');
    expect(delta.entries.first.important, isTrue);
    expect(delta.entries.first.shown, 'Allumé');
  });

  test('un appareil inconnu qui s\'annonce est affiché sans son identifiant technique', () {
    JournalEntry entry(String message) =>
        JournalEntry(id: 1, at: DateTime(2026), level: Level.info, source: 'System', device: '', deviceName: '', message: message, by: '');
    expect(entry('Nouvel appareil détecté sur le Wi-Fi : bf1234 (192.168.1.42, protocole 3.4)').shown, 'Nouvel appareil détecté sur le Wi-Fi · 192.168.1.42');
    expect(entry('Recherche d\'appareils sur le Wi-Fi').shown, 'Recherche d\'appareils sur le Wi-Fi');
  });
}
