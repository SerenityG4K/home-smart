/// Navigateur : l'app est une page du serveur HomeSmart (`/app/`). L'adresse est donc celle de la
/// page, le certificat est vérifié par le navigateur, et la session est un cookie que le code de
/// la page ne peut pas lire (HttpOnly).
library;

import 'dart:async';
import 'dart:convert';
import 'dart:js_interop';
import 'dart:js_interop_unsafe';
import 'dart:typed_data';
import 'dart:ui' as ui;
import 'dart:ui_web' as ui_web;

import 'package:web/web.dart' as web;

import '../api/connection.dart';
import '../api/profile.dart';
import '../api/protocol.dart';
import 'browser_name.dart';
import 'types.dart';

web.Location get _page => web.window.location;

Endpoint? get pageEndpoint {
  final port = int.tryParse(_page.port) ?? (_page.protocol == 'https:' ? 443 : 80);
  return Endpoint(_page.hostname, port);
}

/// `/app/?ouvre=journal` : la page demandée par une notification touchée app fermée.
String? get openedPage => Uri.base.queryParameters['ouvre'];

ProfileStore deviceStore() => PageProfileStore();

/// « HomeSmart Web (iPhone) », « HomeSmart Web (Firefox, Linux) ».
Future<String> deviceName() async => 'HomeSmart Web (${browserLabel(web.window.navigator.userAgent, web.window.navigator.maxTouchPoints)})';

bool get _isApple {
  final n = web.window.navigator;
  return RegExp('iPhone|iPad|iPod').hasMatch(n.userAgent) || (n.userAgent.contains('Macintosh') && n.maxTouchPoints > 1);
}

/// Posée sur l'écran d'accueil (ou installée) : la page n'a plus la barre du navigateur.
bool get _installed {
  final apple = web.window.navigator.getProperty<JSAny?>('standalone'.toJS);
  return apple.dartify() == true || web.window.matchMedia('(display-mode: standalone)').matches;
}

// ---- Session --------------------------------------------------------------------------------

/// La session est tenue par le cookie de la page : le jeton n'est jamais remis à l'app.
const bool pageSession = true;

/// Passé `limit`, la requête est abandonnée pour de bon : une réponse tardive ne pose plus de cookie.
Future<(int, Map<String, Object?>, int?)> _post(String path, Map<String, Object?> body, {Duration limit = const Duration(seconds: 15)}) async {
  final headers = web.Headers()
    ..set('content-type', 'application/json')
    // Exigé par le serveur : un autre site ne peut pas l'envoyer.
    ..set('x-homesmart', '1');
  final web.Response r;
  final stop = web.AbortController();
  final timer = Timer(limit, () => stop.abort());
  try {
    r = await web.window.fetch(path.toJS, web.RequestInit(method: 'POST', headers: headers, body: jsonEncode(body).toJS, credentials: 'same-origin', redirect: 'error', signal: stop.signal)).toDart;
  } catch (_) {
    throw NetworkFailure(timer.isActive ? 'serveur injoignable' : 'pas de réponse du serveur');
  } finally {
    timer.cancel();
  }
  Map<String, Object?> said = const {};
  try {
    said = (jsonDecode((await r.text().toDart).toDart) as Map).cast<String, Object?>();
  } catch (_) {
    // Réponse d'un proxy, sans rapport avec HomeSmart.
  }
  return (r.status, said, int.tryParse(r.headers.get('retry-after') ?? ''));
}

/// Ouvre la session de la page. `null` : acceptée (le cookie est posé), avec son identifiant abrégé ;
/// sinon le refus, sous la forme du message `denied` du canal.
Future<(Map<String, Object?>?, String)> pageLogin(Map<String, Object?> login) async {
  final (status, said, retry) = await _post('/api/app/login', login);
  if (status == 200) {
    return (null, '${said['session'] ?? ''}');
  }
  final error = said['error'];
  if (error is! String) {
    throw NetworkFailure('réponse $status du serveur');
  }
  return ({'t': 'denied', 'reason': error, 'retry_after_s': retry, 'need_code': said['need_code'] == true}, '');
}

/// Ferme cette session (identifiant abrégé ; vide : celle du cookie) et efface son cookie, ce que seul
/// le serveur peut faire. `false` : il n'a pas répondu, elle est encore ouverte. Une session ouverte
/// depuis dans ce navigateur n'est pas touchée.
Future<bool> pageLogout(String session) async {
  try {
    final (status, _, _) = await _post('/api/app/logout', {'session': session}, limit: const Duration(seconds: 10));
    return status == 200;
  } catch (_) {
    return false;
  }
}

// ---- Canal ----------------------------------------------------------------------------------

class _WebLink implements ServerLink {
  _WebLink(this._ws) {
    _ws.onmessage = (web.MessageEvent e) {
      final d = e.data;
      if (d.isA<JSString>()) {
        _out.add((d as JSString).toDart);
      } else if (d.isA<JSArrayBuffer>()) {
        _out.add((d as JSArrayBuffer).toDart.asUint8List());
      }
    }.toJS;
    _ws.onclose = (web.CloseEvent e) {
      _reason = e.reason;
      unawaited(_out.close());
    }.toJS;
  }

  final web.WebSocket _ws;
  final _out = StreamController<Object?>();
  String? _reason;

  @override
  Stream<Object?> get messages => _out.stream;
  @override
  String? get closeReason => _reason;
  @override
  void send(String text) {
    if (_ws.readyState == web.WebSocket.OPEN) {
      _ws.send(text.toJS);
    }
  }

  @override
  Future<void> close() async => _ws.close();
}

/// Ouvre le canal. Lance une `LinkFailure` (le navigateur ne dit pas pourquoi une connexion rate).
Future<ServerLink> openLink(Endpoint ep, String? pin, {Duration timeout = const Duration(seconds: 12)}) async {
  final ws = web.WebSocket('${_page.protocol == 'https:' ? 'wss' : 'ws'}://${_page.host}$wsPath')..binaryType = 'arraybuffer';
  final open = Completer<void>();
  void failed() {
    if (!open.isCompleted) {
      open.completeError(const NetworkFailure('serveur injoignable'));
    }
  }

  ws
    ..onopen = ((web.Event _) => open.isCompleted ? null : open.complete()).toJS
    ..onerror = ((web.Event _) => failed()).toJS
    ..onclose = ((web.CloseEvent _) => failed()).toJS;
  try {
    await open.future.timeout(timeout);
  } catch (e) {
    ws.close();
    throw e is LinkFailure ? e : const NetworkFailure('délai dépassé');
  }
  return _WebLink(ws);
}

// ---- Fichiers -------------------------------------------------------------------------------

/// Types que l'app reçoit : captures et séquences.
String _mime(String name) => switch (name.toLowerCase().split('.').last) {
      'jpg' || 'jpeg' => 'image/jpeg',
      'png' => 'image/png',
      'mp4' => 'video/mp4',
      _ => 'application/octet-stream',
    };

class _WebFile implements SavedFile {
  _WebFile(this.name, this._blob);
  @override
  final String name;
  final web.Blob _blob;

  @override
  Future<Uint8List> read() async => (await _blob.arrayBuffer().toDart).toDart.asUint8List();

  /// Sur un téléphone, la feuille de partage (« Enregistrer l'image », Messages…) ; sinon, ou si
  /// le navigateur la refuse (préparation trop longue après l'appui), un téléchargement.
  @override
  Future<void> offer(String? title) async {
    final n = web.window.navigator;
    if (n.maxTouchPoints > 0 && n.has('canShare')) {
      final data = web.ShareData(files: [web.File([_blob].toJS, name, web.FilePropertyBag(type: _blob.type))].toJS, title: title ?? name);
      try {
        if (n.canShare(data)) {
          await n.share(data).toDart;
          return;
        }
      } catch (e) {
        // Feuille de partage fermée sans choisir : rien de plus à faire.
        if ((e as JSAny?).isA<web.DOMException>() && (e as web.DOMException).name == 'AbortError') {
          return;
        }
      }
    }
    final url = web.URL.createObjectURL(_blob);
    final a = web.HTMLAnchorElement()
      ..href = url
      ..download = name;
    web.document.body!.append(a);
    a
      ..click()
      ..remove();
    Timer(const Duration(minutes: 1), () => web.URL.revokeObjectURL(url));
  }
}

class _WebDownload implements Download {
  _WebDownload(this._name);
  final String _name;
  final Map<int, Uint8List> _parts = {};

  @override
  void write(int offset, Uint8List data) => _parts[offset] = data;

  @override
  Future<SavedFile> finish() async {
    final order = _parts.keys.toList()..sort();
    return _WebFile(_name, web.Blob([for (final o in order) _parts[o]!.toJS].toJS, web.BlobPropertyBag(type: _mime(_name))));
  }

  @override
  Future<void> abandon() async => _parts.clear();
}

Future<Download> startDownload(String folder, String name) async => _WebDownload(name);

// ---- Son ------------------------------------------------------------------------------------

/// Son des caméras (PCM 16 bits mono) par Web Audio : chaque morceau est joué à la suite du
/// précédent.
class PcmPlayer {
  web.AudioContext? _ctx;

  /// Quand le prochain morceau doit commencer (horloge du contexte audio).
  double _next = 0;

  /// Avance prise au départ : absorbe les petits retards du réseau.
  static const _lead = 0.12;

  /// Retard toléré avant de sauter des morceaux (le son doit suivre l'image).
  static const _late = 1.0;

  bool get available => true;

  /// Un navigateur n'ouvre le son que pendant un appui : à appeler avant toute attente.
  void prepare() {
    final ctx = _ctx ??= web.AudioContext();
    if (ctx.state == 'suspended') {
      ctx.resume();
    }
  }

  Future<bool> play(int rate, Uint8List pcm) async {
    final ctx = _ctx;
    final n = pcm.length ~/ 2;
    if (ctx == null || n == 0 || rate < 3000 || rate > 192000) {
      return ctx != null;
    }
    final now = ctx.currentTime;
    if (_next < now) {
      _next = now + _lead;
    } else if (_next > now + _late) {
      return true;
    }
    final d = ByteData.sublistView(pcm);
    final samples = Float32List(n);
    for (var i = 0; i < n; i++) {
      samples[i] = d.getInt16(i * 2, Endian.little) / 32768;
    }
    final buffer = ctx.createBuffer(1, n, rate)..copyToChannel(samples.toJS, 0);
    ctx.createBufferSource()
      ..buffer = buffer
      ..connect(ctx.destination)
      ..start(_next);
    _next += n / rate;
    return true;
  }

  Future<void> stop() async {
    _next = 0;
    final ctx = _ctx;
    _ctx = null;
    if (ctx != null) {
      await ctx.close().toDart;
    }
  }
}

// ---- Alertes --------------------------------------------------------------------------------

String _b64url(JSArrayBuffer? b) => b == null ? '' : base64Url.encode(b.toDart.asUint8List()).replaceAll('=', '');

Uint8List _unb64url(String s) => base64Url.decode(s.padRight(s.length + (4 - s.length % 4) % 4, '='));

/// Notifications Web Push : le service d'Apple, de Google ou de Mozilla transporte un message que
/// seul cet appareil sait déchiffrer, et réveille `sw.js`, qui l'affiche.
class _WebAlerts implements DeviceAlerts {
  _WebAlerts() {
    if (_hasWorkers) {
      web.window.navigator.serviceWorker.onmessage = (web.MessageEvent e) {
        if (e.data.dartify() == 'ouvre-journal') {
          _opened.add(null);
        }
      }.toJS;
    }
  }

  final _opened = StreamController<void>.broadcast();
  Future<web.ServiceWorkerRegistration?>? _worker;

  static bool get _hasWorkers => web.window.navigator.has('serviceWorker');

  /// Module des notifications ; `null` si le navigateur le refuse (certificat non reconnu).
  Future<web.ServiceWorkerRegistration?> _registration() => _worker ??= () async {
        try {
          await web.window.navigator.serviceWorker.register('sw.js'.toJS).toDart;
          return await web.window.navigator.serviceWorker.ready.toDart.timeout(const Duration(seconds: 10));
        } catch (_) {
          _worker = null;
          return null;
        }
      }();

  @override
  Future<AlertsBlock?> blocked() async {
    // Pas de page « sûre » (certificat refusé) : le navigateur cache tout le reste.
    if (!web.window.isSecureContext) {
      return AlertsBlock.certificate;
    }
    if (!_hasWorkers) {
      return AlertsBlock.browser;
    }
    final worker = await _registration();
    if (worker == null) {
      return AlertsBlock.certificate;
    }
    if (!web.window.has('Notification') || !worker.has('pushManager')) {
      return _isApple && !_installed ? AlertsBlock.install : AlertsBlock.browser;
    }
    return web.Notification.permission == 'denied' ? AlertsBlock.denied : null;
  }

  @override
  Future<PushKeys?> current() async {
    if (!_hasWorkers || web.window.isSecureContext == false) {
      return null;
    }
    final worker = await _registration();
    if (worker == null || !worker.has('pushManager')) {
      return null;
    }
    return _keys(await worker.pushManager.getSubscription().toDart);
  }

  static PushKeys? _keys(web.PushSubscription? s) => s == null ? null : PushKeys(s.endpoint, _b64url(s.getKey('p256dh')), _b64url(s.getKey('auth')));

  @override
  Future<PushKeys> enable(String serverKey) async {
    // En premier : la demande n'est montrée que pendant l'appui.
    final answer = (await web.Notification.requestPermission().toDart).toDart;
    if (answer != 'granted') {
      throw AlertsFailure('Notifications refusées', answer == 'denied' ? AlertsBlock.denied : null);
    }
    final worker = await _registration();
    if (worker == null) {
      throw const AlertsFailure('Certificat non reconnu par le navigateur', AlertsBlock.certificate);
    }
    final old = await worker.pushManager.getSubscription().toDart;
    if (old != null) {
      if (_b64url(old.options.applicationServerKey) == serverKey) {
        return _keys(old)!;
      }
      // Abonné à un autre serveur (réinstallé) : sa clé ne sert plus.
      await old.unsubscribe().toDart;
    }
    try {
      final s = await worker.pushManager.subscribe(web.PushSubscriptionOptionsInit(userVisibleOnly: true, applicationServerKey: _unb64url(serverKey).toJS)).toDart;
      return _keys(s)!;
    } catch (_) {
      throw const AlertsFailure('Le service de notifications du navigateur ne répond pas : réessaie avec Internet');
    }
  }

  @override
  Future<void> disable() async {
    final worker = _hasWorkers ? await _registration() : null;
    if (worker != null && worker.has('pushManager')) {
      await (await worker.pushManager.getSubscription().toDart)?.unsubscribe().toDart;
    }
  }

  @override
  Stream<void> get opened => _opened.stream;

  @override
  void clearBadge() {
    final n = web.window.navigator;
    if (n.has('clearAppBadge')) {
      n.clearAppBadge().toDart.ignore();
    }
  }
}

final DeviceAlerts deviceAlerts = _WebAlerts();

/// Image d'une caméra, décodée par le navigateur hors du fil de la page. Le chemin général de Flutter
/// (`instantiateImageCodec`) recrée un décodeur d'animations à chaque image.
Future<ui.Image> decodeJpeg(Uint8List bytes) async {
  final blob = web.Blob([bytes.toJS].toJS, web.BlobPropertyBag(type: 'image/jpeg'));
  return ui_web.createImageFromImageBitmap(await web.window.createImageBitmap(blob).toDart);
}
