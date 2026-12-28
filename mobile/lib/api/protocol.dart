/// Protocole entre l'app et le serveur HomeSmart : miroir de `src/api.rs` (WebSocket `/api/ws`).
///
/// - Texte (JSON) : `login` / `resume`, puis `call`, `get`, `watch`, `frame_ack`, `logout` ; le
///   serveur répond `welcome` / `denied`, `reply`, `values`, `event`, `progress`, `closed`.
/// - Binaire : un octet de type, puis un en-tête propre au type (images JPEG, son PCM, fichiers).
library;

import 'dart:convert';
import 'dart:typed_data';

import 'package:crypto/crypto.dart';

/// Entier de 64 bits petit-boutiste. Lu en deux moitiés : `getUint64` n'existe pas dans un
/// navigateur, où les entiers sont exacts jusqu'à 2^53 (le serveur ne dépasse pas).
int _u64(ByteData d, int at) => d.getUint32(at + 4, Endian.little) * 0x100000000 + d.getUint32(at, Endian.little);

/// Version du protocole, comparée par le serveur à la connexion.
const int protocolVersion = 1;

/// Port HTTPS par défaut du serveur.
const int defaultPort = 8130;

/// Chemin de la WebSocket.
const String wsPath = '/api/ws';

/// Valeur renvoyée à la place d'un secret (clé, mot de passe) : jamais le vrai.
const String redacted = '••••••••';

/// Types des messages binaires (premier octet).
abstract final class BinaryKind {
  static const int liveFrame = 1;
  static const int playbackFrame = 2;
  static const int liveAudio = 3;
  static const int playbackAudio = 4;
  static const int fileChunk = 5;
}

/// Empreinte d'un certificat (DER), au format du serveur et du client de bureau : SHA-256 en
/// hexadécimal majuscule, octets séparés par « : ».
String fingerprintOf(List<int> der) =>
    sha256.convert(der).bytes.map((b) => b.toRadixString(16).padLeft(2, '0').toUpperCase()).join(':');

/// Adresse du serveur refusée.
class EndpointError implements Exception {
  EndpointError(this.message);
  final String message;
  @override
  String toString() => message;
}

/// Adresse du serveur décomposée (mêmes règles que `client::profile::endpoint`).
class Endpoint {
  const Endpoint(this.host, this.port);

  final String host;
  final int port;

  /// Clé des empreintes retenues : « hôte:port ».
  String get key => '$host:$port';

  Uri get wsUri => Uri(scheme: 'wss', host: host, port: port, path: wsPath);

  /// Pour l'affichage.
  String get display {
    final h = host.contains(':') ? '[$host]' : host;
    return port == 443 ? 'https://$h' : 'https://$h:$port';
  }

  /// `https://hôte[:port][/…]` ou `hôte[:port]` : HTTPS seulement (`http://` refusé). Sans port :
  /// 443 avec `https://` (derrière un proxy), sinon celui du serveur HomeSmart.
  static Endpoint parse(String text) {
    final s = text.trim();
    if (s.isEmpty) {
      throw EndpointError('Indique l\'adresse du serveur');
    }
    final lower = s.toLowerCase();
    if (lower.startsWith('http://') || lower.startsWith('ws://')) {
      throw EndpointError('HTTPS seulement : le serveur HomeSmart refuse les connexions en clair');
    }
    final hasScheme = s.contains('://');
    final uri = Uri.tryParse(hasScheme ? s : 'https://$s');
    if (uri == null || uri.host.isEmpty) {
      throw EndpointError('Adresse du serveur invalide');
    }
    if (uri.scheme != 'https' && uri.scheme != 'wss') {
      throw EndpointError('HTTPS seulement');
    }
    final rest = hasScheme ? s.substring(s.indexOf('://') + 3) : s;
    final authority = rest.split('/').first;
    final explicit = RegExp(r'^(?:\[[^\]]+\]|[^:\[\]]+):(\d+)$').firstMatch(authority)?.group(1);
    final port = explicit != null ? int.parse(explicit) : (hasScheme ? 443 : defaultPort);
    if (port <= 0 || port > 65535) {
      throw EndpointError('Port invalide');
    }
    return Endpoint(uri.host, port);
  }

  @override
  bool operator ==(Object other) => other is Endpoint && other.host == host && other.port == port;

  @override
  int get hashCode => Object.hash(host, port);
}

/// En-tête commun des images et du son : `[type][len id][id]`.
class CamHeader {
  const CamHeader(this.kind, this.cam, this.rest);
  final int kind;
  final String cam;
  final Uint8List rest;

  static CamHeader? read(Uint8List b) {
    if (b.length < 2) {
      return null;
    }
    final len = b[1];
    if (b.length < 2 + len) {
      return null;
    }
    final String cam;
    try {
      cam = utf8.decode(Uint8List.sublistView(b, 2, 2 + len));
    } on FormatException {
      return null;
    }
    return CamHeader(b[0], cam, Uint8List.sublistView(b, 2 + len));
  }
}

/// Image d'une caméra : `[1|2][len id][id][seq u64][largeur u16][hauteur u16][JPEG…]`.
class CameraFrame {
  const CameraFrame({required this.cam, required this.playback, required this.seq, required this.width, required this.height, required this.jpeg});

  final String cam;
  final bool playback;
  final int seq;
  final int width;
  final int height;
  final Uint8List jpeg;

  static CameraFrame? parse(Uint8List b) {
    final h = CamHeader.read(b);
    if (h == null || (h.kind != BinaryKind.liveFrame && h.kind != BinaryKind.playbackFrame) || h.rest.length < 12) {
      return null;
    }
    final d = ByteData.sublistView(h.rest);
    return CameraFrame(
      cam: h.cam,
      playback: h.kind == BinaryKind.playbackFrame,
      seq: _u64(d, 0),
      width: d.getUint16(8, Endian.little),
      height: d.getUint16(10, Endian.little),
      jpeg: Uint8List.sublistView(h.rest, 12),
    );
  }
}

/// Son d'une caméra : `[3|4][len id][id][fréquence u32][PCM 16 bits petit-boutiste…]` (mono).
class AudioChunk {
  const AudioChunk({required this.cam, required this.playback, required this.rate, required this.pcm});

  final String cam;
  final bool playback;
  final int rate;

  /// Échantillons 16 bits petit-boutistes.
  final Uint8List pcm;

  static AudioChunk? parse(Uint8List b) {
    final h = CamHeader.read(b);
    if (h == null || (h.kind != BinaryKind.liveAudio && h.kind != BinaryKind.playbackAudio) || h.rest.length < 4) {
      return null;
    }
    final rate = ByteData.sublistView(h.rest).getUint32(0, Endian.little);
    return AudioChunk(cam: h.cam, playback: h.kind == BinaryKind.playbackAudio, rate: rate, pcm: Uint8List.sublistView(h.rest, 4));
  }
}

/// Morceau d'un fichier téléchargé : `[5][transfert u64][position u64][octets…]`.
class FileChunk {
  const FileChunk(this.transfer, this.offset, this.data);
  final int transfer;
  final int offset;
  final Uint8List data;

  static FileChunk? parse(Uint8List b) {
    if (b.length < 17 || b[0] != BinaryKind.fileChunk) {
      return null;
    }
    final d = ByteData.sublistView(b);
    return FileChunk(_u64(d, 1), _u64(d, 9), Uint8List.sublistView(b, 17));
  }
}

/// Messages texte envoyés au serveur.
abstract final class ClientMsg {
  /// `code` : code de double authentification (ou code de secours), quand le serveur l'a demandé.
  static Map<String, Object?> login(String user, String password, String client, bool remember, {String? code}) => {
        't': 'login',
        'user': user,
        'password': password,
        'client': client,
        'remember': remember,
        'protocol': protocolVersion,
        'code': ?code,
      };

  static Map<String, Object?> resume(String token, String client) => {'t': 'resume', 'token': token, 'client': client, 'protocol': protocolVersion};

  static Map<String, Object?> call(int id, String method, List<Object?> args) => {'t': 'call', 'id': id, 'method': method, 'args': args};

  static Map<String, Object?> get(int id, List<GetKey> keys) => {'t': 'get', 'id': id, 'keys': [for (final k in keys) k.toJson()]};

  static Map<String, Object?> watch(List<WatchCam> cams) => {'t': 'watch', 'cams': [for (final c in cams) c.toJson()]};

  static Map<String, Object?> frameAck(String cam, bool playback) => {'t': 'frame_ack', 'cam': cam, 'playback': playback};

  static Map<String, Object?> logout() => {'t': 'logout'};
}

/// Une lecture groupée : la méthode, ses arguments, l'empreinte de la valeur déjà connue.
class GetKey {
  const GetKey(this.method, this.args, this.hash);
  final String method;
  final List<Object?> args;
  final int hash;

  Map<String, Object?> toJson() => {'method': method, 'args': args, 'hash': hash};
}

/// Flux d'une caméra : léger ou HD.
enum Quality {
  sub('sub', 'Fluide'),
  main('main', 'HD');

  const Quality(this.wire, this.label);
  final String wire;
  final String label;
}

/// Une caméra regardée, à la largeur voulue au plus.
class WatchCam {
  const WatchCam(this.id, {this.maxWidth = 0, this.want = Quality.sub, this.playback = false});
  final String id;
  final int maxWidth;
  final Quality want;
  final bool playback;

  Map<String, Object?> toJson() => {'id': id, 'playback': playback, 'max_width': maxWidth, 'want': want.wire};

  @override
  bool operator ==(Object other) => other is WatchCam && other.id == id && other.maxWidth == maxWidth && other.want == want && other.playback == playback;

  @override
  int get hashCode => Object.hash(id, maxWidth, want, playback);
}
