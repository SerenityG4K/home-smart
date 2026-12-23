import 'dart:convert';
import 'dart:typed_data';

import 'package:flutter_test/flutter_test.dart';
import 'package:homesmart_mobile/api/connection.dart';
import 'package:homesmart_mobile/api/models.dart';
import 'package:homesmart_mobile/api/protocol.dart';
import 'package:homesmart_mobile/ui/freebox_page.dart';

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
