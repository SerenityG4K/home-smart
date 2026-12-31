/// Téléphone (et version Windows de mise au point) : TLS avec la règle de certificat du client de
/// bureau (`src/client/conn.rs`) : un certificat signé par une autorité reconnue pour son nom est
/// accepté (Let's Encrypt derrière nginx) ; sinon, seulement s'il a l'empreinte retenue pour ce
/// serveur. Inconnu : son empreinte remonte, à comparer avant de l'accepter. Différent : alerte.
library;

import 'dart:async';
import 'dart:io';
import 'dart:ui' as ui;

import 'package:device_info_plus/device_info_plus.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:path_provider/path_provider.dart';
import 'package:share_plus/share_plus.dart';

import '../api/connection.dart';
import '../api/profile.dart';
import '../api/protocol.dart';
import 'types.dart';

/// L'adresse du serveur est tapée par l'utilisateur.
Endpoint? get pageEndpoint => null;

/// Page demandée à l'ouverture (touche d'une notification) : seulement dans le navigateur.
String? get openedPage => null;

ProfileStore deviceStore() => DeviceProfileStore();

/// Nom présenté au serveur, noté au journal avec chaque action : « HomeSmart Mobile (modèle) ».
Future<String> deviceName() async {
  String model = '';
  try {
    final info = DeviceInfoPlugin();
    if (Platform.isAndroid) {
      final a = await info.androidInfo;
      model = '${a.manufacturer} ${a.model}'.trim();
    } else if (Platform.isIOS) {
      final i = await info.iosInfo;
      model = i.modelName.isNotEmpty ? i.modelName : i.model;
    } else if (Platform.isWindows) {
      model = (await info.windowsInfo).computerName;
    }
  } catch (_) {
    // Modèle inconnu : le nom seul suffit.
  }
  final short = model.length > 40 ? model.substring(0, 40) : model;
  return short.isEmpty ? 'HomeSmart Mobile' : 'HomeSmart Mobile ($short)';
}

// ---- Canal ----------------------------------------------------------------------------------

class _IoLink implements ServerLink {
  _IoLink(this._ws);
  final WebSocket _ws;

  @override
  Stream<Object?> get messages => _ws;
  @override
  String? get closeReason => _ws.closeReason;
  @override
  void send(String text) => _ws.add(text);
  @override
  Future<void> close() => _ws.close();
}

/// Ouvre le canal. Lance une `LinkFailure`.
Future<ServerLink> openLink(Endpoint ep, String? pin, {Duration timeout = const Duration(seconds: 12)}) async {
  String? seen;
  final http = HttpClient()
    ..connectionTimeout = const Duration(seconds: 10)
    ..badCertificateCallback = (X509Certificate cert, String host, int port) {
      final fp = fingerprintOf(cert.der);
      seen = fp;
      return acceptCertificate(fp, pin);
    };
  try {
    // La WebSocket, une fois ouverte, ne dépend plus du client HTTP (socket détaché).
    final ws = await WebSocket.connect(ep.wsUri.toString(), customClient: http, compression: CompressionOptions.compressionOff).timeout(timeout);
    ws.pingInterval = const Duration(seconds: 25);
    return _IoLink(ws);
  } catch (e) {
    http.close(force: true);
    throw _failure(e, seen, pin);
  }
}

LinkFailure _failure(Object e, String? seen, String? pin) => switch (e) {
      LinkFailure f => f,
      TimeoutException() => const NetworkFailure('délai dépassé'),
      // Poignée de main refusée (HandshakeException en est une).
      TlsException(:final message) => certificateFailure(seen, pin) ?? NetworkFailure('TLS : $message'),
      SocketException(:final osError, :final message) => NetworkFailure((osError?.message.isNotEmpty ?? false) ? osError!.message : message),
      WebSocketException(:final message) => NetworkFailure(message),
      HttpException(:final message) => NetworkFailure(message),
      _ => NetworkFailure('$e'),
    };

/// Le téléphone garde son jeton et s'authentifie sur le canal : pas de session de page.
const bool pageSession = false;
Future<(Map<String, Object?>?, String)> pageLogin(Map<String, Object?> login) => throw UnsupportedError('navigateur seulement');
Future<bool> pageLogout(String session) async => true;

// ---- Fichiers -------------------------------------------------------------------------------

class _IoFile implements SavedFile {
  _IoFile(this._file);
  final File _file;

  @override
  String get name => _file.uri.pathSegments.last;
  @override
  Future<Uint8List> read() => _file.readAsBytes();
  @override
  Future<void> offer(String? title) async {
    if (Platform.isAndroid || Platform.isIOS) {
      await SharePlus.instance.share(ShareParams(files: [XFile(_file.path)], text: title));
    }
  }
}

class _IoDownload implements Download {
  _IoDownload(this._file, this._out);
  final File _file;
  final RandomAccessFile _out;

  @override
  void write(int offset, Uint8List data) => _out
    ..setPositionSync(offset)
    ..writeFromSync(data);

  @override
  Future<SavedFile> finish() async {
    _out.closeSync();
    return _IoFile(_file);
  }

  @override
  Future<void> abandon() async {
    try {
      _out.closeSync();
    } catch (_) {
      // Déjà fermé.
    }
    if (await _file.exists()) {
      await _file.delete();
    }
  }
}

/// Dossier des fichiers reçus (temporaire, sauf dans les essais).
@visibleForTesting
Directory? downloadsDir;

/// Prépare la réception de `name` ; un fichier de même nom n'est pas écrasé.
Future<Download> startDownload(String folder, String name) async {
  final base = downloadsDir ?? await getTemporaryDirectory();
  final dir = await Directory('${base.path}${Platform.pathSeparator}$folder').create(recursive: true);
  var file = File('${dir.path}${Platform.pathSeparator}$name');
  for (var n = 2; await file.exists(); n++) {
    final dot = name.lastIndexOf('.');
    final stem = dot > 0 ? name.substring(0, dot) : name;
    final ext = dot > 0 ? name.substring(dot) : '';
    file = File('${dir.path}${Platform.pathSeparator}$stem ($n)$ext');
  }
  return _IoDownload(file, await file.open(mode: FileMode.write));
}

// ---- Son ------------------------------------------------------------------------------------

/// Lecture du son des caméras (PCM 16 bits mono) par un petit canal natif : AudioTrack (Android),
/// AVAudioEngine (iOS). Ailleurs (version Windows de mise au point) : indisponible.
class PcmPlayer {
  static const _channel = MethodChannel('homesmart/pcm');

  int? _rate;
  bool _available = true;

  bool get available => _available;

  /// À appeler dans l'appui qui demande le son (exigé par les navigateurs) : rien à faire ici.
  void prepare() {}

  /// Joue un morceau (démarre ou redémarre la sortie si la fréquence change). `false` : pas de
  /// sortie son sur cette plateforme.
  Future<bool> play(int rate, Uint8List pcm) async {
    if (!_available) {
      return false;
    }
    try {
      if (_rate != rate) {
        await _channel.invokeMethod<void>('start', {'rate': rate});
        _rate = rate;
      }
      await _channel.invokeMethod<void>('write', pcm);
      return true;
    } on MissingPluginException {
      _available = false;
      return false;
    } on PlatformException {
      _rate = null;
      return false;
    }
  }

  Future<void> stop() async {
    _rate = null;
    if (!_available) {
      return;
    }
    try {
      await _channel.invokeMethod<void>('stop');
    } on MissingPluginException {
      _available = false;
    } on PlatformException {
      // Déjà arrêtée.
    }
  }
}

// ---- Alertes --------------------------------------------------------------------------------

/// Sans service d'Apple ni de Google dans l'app installée : les alertes passent par l'app web.
class _NoAlerts implements DeviceAlerts {
  const _NoAlerts();
  @override
  Future<AlertsBlock?> blocked() async => AlertsBlock.native;
  @override
  Future<PushKeys?> current() async => null;
  @override
  Future<PushKeys> enable(String serverKey) => throw const AlertsFailure('Avec l\'app web seulement', AlertsBlock.native);
  @override
  Future<void> disable() async {}
  @override
  Stream<void> get opened => const Stream.empty();
  @override
  void clearBadge() {}
}

const DeviceAlerts deviceAlerts = _NoAlerts();

/// Image d'une caméra, décodée par le système hors du fil de l'interface.
Future<ui.Image> decodeJpeg(Uint8List bytes) async {
  final codec = await ui.instantiateImageCodec(bytes);
  final frame = await codec.getNextFrame();
  codec.dispose();
  return frame.image;
}
