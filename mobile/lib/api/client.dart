/// Client du serveur HomeSmart : connexion, session, appels, lectures groupées (avec empreinte),
/// journal, images et son des caméras, téléchargements, reconnexion par jeton.
library;

import 'dart:async';
import 'dart:convert';

import 'package:flutter/foundation.dart';

import '../platform/platform.dart';
import 'alerts.dart';
import 'connection.dart';
import 'ha.dart';
import 'models.dart';
import 'native.dart';
import 'profile.dart';
import 'protocol.dart';
import 'recording.dart';

/// Étape du lien avec le serveur.
enum LinkPhase {
  /// Pas de session : écran de connexion.
  loggedOut,
  connecting,
  online,

  /// Session gardée, serveur injoignable : on réessaie.
  offline,

  /// Certificat inconnu : empreinte à comparer.
  untrusted,

  /// Certificat différent de celui retenu.
  changed,

  /// Identifiants refusés, trop d'essais…
  denied,

  /// Mot de passe accepté : le compte demande son code de double authentification (`reason` :
  /// le code précédent était faux).
  needCode,
}

@immutable
class LinkState {
  const LinkState(this.phase, {this.reason, this.fingerprint, this.expected, this.retryAfterS});
  final LinkPhase phase;
  final String? reason;

  /// Empreinte vue (inconnue ou différente).
  final String? fingerprint;

  /// Empreinte retenue (certificat changé).
  final String? expected;
  final int? retryAfterS;
}

/// Appel refusé ou échoué (message du serveur, en français).
class CallError implements Exception {
  CallError(this.message);
  final String message;
  @override
  String toString() => message;
}

/// Rien reçu à temps.
class _NoAnswer extends CallError {
  _NoAnswer() : super('Pas de réponse du serveur');
}

class _Pending {
  _Pending(this.completer, this.timer);
  final Completer<Object?> completer;
  final Timer timer;
}

class _Incoming {
  _Incoming(this.file);
  final Download file;
  int? size;
  int received = 0;
  final Completer<void> done = Completer<void>();
}

class HomeSmartClient extends ChangeNotifier {
  HomeSmartClient({required this.store, required this.clientName, this.pollEvery = const Duration(seconds: 1), DeviceAlerts? alerts, this.closePage = pageLogout, this.closeAgainAfter = const Duration(seconds: 15)}) : alerts = alerts ?? deviceAlerts;

  final ProfileStore store;

  /// Notifications de cet appareil.
  final DeviceAlerts alerts;

  /// Navigateur : ferme cette session, tenue par le cookie de la page (`false` : serveur injoignable).
  final Future<bool> Function(String session) closePage;
  final Duration closeAgainAfter;

  /// Nom présenté au serveur, noté au journal avec chaque action : « HomeSmart Mobile (…) ».
  final String clientName;
  final Duration pollEvery;

  Profile profile = Profile();
  LinkState state = const LinkState(LinkPhase.loggedOut);
  Welcome? welcome;

  List<DeviceBrief> devices = const [];
  List<CameraInfo> cameras = const [];
  bool devicesLoaded = false;
  bool camerasLoaded = false;

  /// Journal, le plus récent d'abord (500 entrées au plus).
  final List<JournalEntry> journal = [];
  int journalLastId = 0;
  bool journalLoaded = false;

  /// Avance à chaque changement du journal (la liste est modifiée sur place).
  int journalRevision = 0;

  /// Dernière entrée vue dans l'onglet Journal (alertes non lues : au-delà).
  int alertsSeen = 0;

  String? _password;
  bool _remember = true;

  /// Code de double authentification à joindre à la prochaine connexion par mot de passe.
  String? _code;
  String? _token;
  ServerLink? _ws;
  StreamSubscription<dynamic>? _sub;
  bool _paused = false;
  bool _disposed = false;
  int _nextId = 1;
  int _generation = 0;
  final Map<int, _Pending> _pending = {};
  final Map<int, _Incoming> _downloads = {};
  final Map<String, int> _hashes = {};
  Timer? _poll;
  Timer? _retry;
  Timer? _soon;
  Timer? _closeAgain;
  Duration _backoff = const Duration(milliseconds: 500);
  bool _polling = false;
  bool _pollAgain = false;
  bool _syncing = false;
  bool _syncAgain = false;
  final Map<String, List<WatchCam>> _watchers = {};
  List<WatchCam> _watch = const [];
  final _frames = StreamController<CameraFrame>.broadcast();
  final _audio = StreamController<AudioChunk>.broadcast();

  Stream<CameraFrame> get frames => _frames.stream;
  Stream<AudioChunk> get audio => _audio.stream;

  Endpoint? get endpoint {
    final page = pageEndpoint;
    if (page != null) {
      return page;
    }
    try {
      return Endpoint.parse(profile.server);
    } on EndpointError {
      return null;
    }
  }

  /// Empreinte retenue pour le serveur actuel.
  String? get pin {
    final ep = endpoint;
    return ep == null ? null : profile.pins[ep.key];
  }

  /// Une session existe (ouverte, ou gardée et en cours de reprise).
  bool get hasSession => welcome != null || (_token != null && state.phase != LinkPhase.loggedOut);

  bool get online => state.phase == LinkPhase.online;

  bool can(String perm) => welcome?.can(perm) ?? false;

  /// Une Freebox est associée au serveur (la page se lit à part, seulement quand elle est ouverte).
  bool freeboxPaired = false;

  /// Intégrations Home Assistant : le module et les appareils qui en viennent (vides sur un serveur
  /// plus ancien).
  HaView ha = const HaView();
  List<HaDevice> haDevices = const [];

  /// Le serveur connaît ce module.
  bool haSupported = false;

  /// Réseaux parlés par le serveur lui-même ; vide s'il est trop ancien.
  List<NetView> nets = const [];

  /// Appareils prévenus app fermée (`null` : pas encore lu, ou serveur trop ancien).
  AlertsView? alertsView;

  /// Ce qui empêche les alertes sur cet appareil, une fois regardé (`alertsChecked`).
  AlertsBlock? alertsBlock;
  bool alertsChecked = false;

  int get unreadAlerts => journal.where((e) => e.important && e.id > alertsSeen).length;

  // ---- Session -----------------------------------------------------------------------------

  Future<void> start() async {
    profile = await store.load();
    _token = await store.loadToken();
    final unfinished = await store.loadUnfinishedLogout();
    if (unfinished != null) {
      final closed = await _finishLogout(unfinished);
      // Une autre session, ouverte depuis dans un autre onglet, reste.
      if (_token == null || _pageId == unfinished || _pageId.isEmpty) {
        _token = null;
        await store.saveToken('');
        _setState(LinkState(LinkPhase.loggedOut, reason: closed ? null : unfinishedLogout));
        return;
      }
    }
    if (_token != null && endpoint != null) {
      _connect();
    } else {
      _token = null;
      _notify();
    }
  }

  /// Connexion par identifiant et mot de passe. Lance `EndpointError` si l'adresse est refusée
  /// (dans un navigateur, c'est toujours celle de la page).
  Future<void> login({required String server, required String user, required String password, required bool remember}) async {
    final ep = pageEndpoint ?? Endpoint.parse(server);
    profile
      ..server = ep.display
      ..user = user.trim()
      ..remember = remember;
    await store.save(profile);
    _password = password;
    _remember = remember;
    _code = null;
    _token = null;
    _connect();
  }

  /// Code de double authentification (ou code de secours) demandé après le mot de passe.
  void submitCode(String code) {
    if (_password == null || state.phase != LinkPhase.needCode) {
      return;
    }
    _code = code.trim();
    _connect();
  }

  /// Accepte le certificat vu, après comparaison de son empreinte avec celle du serveur.
  Future<void> trust(String fingerprint) async {
    final ep = endpoint;
    if (ep == null) {
      return;
    }
    profile.pins[ep.key] = fingerprint;
    await store.save(profile);
    _connect();
  }

  /// Abandonne la connexion en cours : retour à l'écran de connexion.
  void cancel() {
    _password = null;
    _code = null;
    _retry?.cancel();
    _closeSocket();
    if (welcome == null) {
      _token = null;
    }
    _setState(const LinkState(LinkPhase.loggedOut));
  }

  /// Ferme la session : le jeton est révoqué sur le serveur.
  Future<void> logout() async {
    final session = _pageId;
    if (pageSession) {
      // Noté en premier : la page peut être fermée avant la fin.
      await store.saveUnfinishedLogout(session);
    }
    final reached = online;
    // Sans session, plus d'alertes : le serveur oublie cet appareil, et le navigateur aussi.
    await store.saveAlerts(null);
    try {
      await alerts.disable();
    } catch (_) {
      // Le serveur ne lui enverra plus rien de toute façon.
    }
    if (online) {
      _sendJson(ClientMsg.logout());
    }
    final closed = await _finishLogout(session);
    await _endSession(closed ? (pageSession || reached ? null : forgottenHere) : unfinishedLogout);
  }

  /// Navigateur : identifiant abrégé de la session de la page (vide : pas encore connu).
  String get _pageId => switch (_token?.split(':')) { ['cookie', final id] => id, _ => '' };

  static const forgottenHere = 'Serveur injoignable : cet appareil a oublié sa session, mais elle reste dans la liste du serveur jusqu\'à son expiration.';

  static const unfinishedLogout = 'Serveur injoignable : ta session n\'est pas encore fermée. Laisse cette page ouverte, elle le sera dès qu\'il répondra.';

  /// Navigateur : ferme la session de la page, et recommence tant que le serveur ne répond pas. Seul lui
  /// peut effacer le cookie : sans cela, la personne suivante sur cet ordinateur pourrait la reprendre.
  /// Seulement celle-là : une nouvelle a pu s'ouvrir entre-temps, ici ou dans un autre onglet.
  Future<bool> _finishLogout(String session) async {
    _closeAgain?.cancel();
    await store.saveUnfinishedLogout(session);
    if (await closePage(session)) {
      if (await store.loadUnfinishedLogout() == session) {
        await store.saveUnfinishedLogout(null);
      }
      if (!_disposed && state.phase == LinkPhase.loggedOut && state.reason == unfinishedLogout) {
        _setState(const LinkState(LinkPhase.loggedOut));
      }
      return true;
    }
    if (!_disposed) {
      _closeAgain?.cancel();
      _closeAgain = Timer(closeAgainAfter, () => _finishLogout(session));
    }
    return false;
  }

  /// L'app passe en arrière-plan : la connexion est fermée (batterie), reprise au retour.
  void pause() {
    // Sans jeton (connexion par mot de passe en cours, écran de connexion) : rien à reprendre.
    if (_paused || _token == null) {
      return;
    }
    _paused = true;
    _retry?.cancel();
    if (_ws != null || state.phase == LinkPhase.connecting || state.phase == LinkPhase.offline) {
      _closeSocket();
      _setState(const LinkState(LinkPhase.offline, reason: 'en pause'));
    }
  }

  void resume() {
    if (!_paused) {
      return;
    }
    _paused = false;
    if (_token != null && const [LinkPhase.offline, LinkPhase.connecting].contains(state.phase)) {
      _connect();
    }
  }

  Future<void> _endSession(String? reason) async {
    _retry?.cancel();
    _closeSocket();
    _password = null;
    _code = null;
    _token = null;
    welcome = null;
    devices = const [];
    cameras = const [];
    devicesLoaded = false;
    camerasLoaded = false;
    freeboxPaired = false;
    ha = const HaView();
    haDevices = const [];
    haSupported = false;
    nets = const [];
    alertsView = null;
    journal.clear();
    journalRevision++;
    journalLoaded = false;
    journalLastId = 0;
    _hashes.clear();
    await store.saveToken('');
    _setState(LinkState(LinkPhase.loggedOut, reason: reason));
  }

  void _connect() {
    final ep = endpoint;
    if (ep == null) {
      _setState(const LinkState(LinkPhase.loggedOut, reason: 'Adresse du serveur invalide'));
      return;
    }
    final password = _password;
    final token = _token;
    if (password == null && token == null) {
      _setState(const LinkState(LinkPhase.loggedOut));
      return;
    }
    _retry?.cancel();
    _closeSocket();
    final gen = _generation;
    if (state.phase != LinkPhase.offline) {
      _setState(const LinkState(LinkPhase.connecting));
    }
    () async {
      try {
        final login = password == null ? null : ClientMsg.login(profile.user, password, clientName, _remember, code: _code);
        // Navigateur : le mot de passe passe par la page, qui reçoit la session dans un cookie ;
        // le canal, ouvert ensuite, la reprend (jeton vide : celui du cookie).
        final viaPage = pageSession && login != null;
        var (msg, opened) = viaPage ? await pageLogin(login) : (null, '');
        if (gen != _generation || _disposed) {
          // Abandonnée pendant que le serveur l'acceptait : la session ouverte pour rien est fermée.
          if (viaPage && msg == null && opened.isNotEmpty) {
            unawaited(_finishLogout(opened));
          }
          return;
        }
        if (msg == null) {
          final ws = await openLink(ep, pin);
          if (gen != _generation || _disposed) {
            await ws.close();
            return;
          }
          _ws = ws;
          final first = Completer<Map<String, Object?>>();
          _sub = ws.messages.listen(
            (data) => _onData(gen, data, first),
            onDone: () => _onClosed(gen, first, ws.closeReason),
            onError: (Object e) => _onClosed(gen, first, '$e'),
            cancelOnError: true,
          );
          _sendJson(!pageSession && login != null ? login : ClientMsg.resume(pageSession ? '' : token!, clientName));
          msg = await first.future.timeout(const Duration(seconds: 20));
          if (gen != _generation) {
            return;
          }
        }
        switch (msg['t']) {
          case 'welcome':
            await _onWelcome(Welcome.fromJson(msg), loggedIn: password != null);
          case 'denied':
            final reason = msg['reason'] is String ? msg['reason'] as String : 'Accès refusé';
            final retry = msg['retry_after_s'] is num ? (msg['retry_after_s'] as num).toInt() : null;
            _closeSocket();
            final sentCode = _code != null;
            _code = null;
            if (password == null) {
              // Jeton refusé (expiré, révoqué) : nouvelle connexion par mot de passe.
              await _endSession(reason);
            } else if (msg['need_code'] == true) {
              // Mot de passe juste : il garde le temps de taper le code.
              _setState(LinkState(LinkPhase.needCode, reason: sentCode ? reason : null));
            } else {
              _password = null;
              _setState(LinkState(LinkPhase.denied, reason: reason, retryAfterS: retry));
            }
          default:
            throw const NetworkFailure('réponse inattendue du serveur');
        }
      } on UntrustedFailure catch (f) {
        if (gen == _generation) {
          _setState(LinkState(LinkPhase.untrusted, fingerprint: f.fingerprint));
        }
      } on ChangedFailure catch (f) {
        if (gen == _generation) {
          _setState(LinkState(LinkPhase.changed, fingerprint: f.seen, expected: f.expected));
        }
      } catch (e) {
        if (gen != _generation) {
          return;
        }
        final reason = e is TimeoutException ? 'pas de réponse du serveur' : '$e';
        _closeSocket();
        if (_token != null) {
          _setState(LinkState(LinkPhase.offline, reason: reason));
          _scheduleRetry();
        } else {
          _password = null;
          _setState(LinkState(LinkPhase.loggedOut, reason: 'Serveur injoignable : $reason'));
        }
      }
    }();
  }

  Future<void> _onWelcome(Welcome w, {required bool loggedIn}) async {
    welcome = w;
    // Navigateur : le serveur ne remet pas le jeton ; ce mot dit seulement qu'une session existe.
    final token = pageSession ? 'cookie:${w.session}' : w.token;
    _token = token;
    _password = null;
    _code = null;
    _backoff = const Duration(milliseconds: 500);
    _hashes.clear();
    if (loggedIn) {
      await store.saveToken(_remember || pageSession ? token : '');
    }
    _setState(const LinkState(LinkPhase.online));
    if (_watch.isNotEmpty) {
      _sendJson(ClientMsg.watch(_watch));
    }
    _poll?.cancel();
    _poll = Timer.periodic(pollEvery, (_) => refresh());
    unawaited(refresh());
    unawaited(syncJournal());
    unawaited(syncAlerts(loggedIn: loggedIn));
  }

  void _scheduleRetry() {
    _retry?.cancel();
    if (_paused || _disposed) {
      return;
    }
    _retry = Timer(_backoff, _connect);
    final next = _backoff * 2;
    _backoff = next > const Duration(seconds: 8) ? const Duration(seconds: 8) : next;
  }

  void _closeSocket() {
    _generation++;
    _poll?.cancel();
    _soon?.cancel();
    _soon = null;
    unawaited(_sub?.cancel());
    _sub = null;
    unawaited(_ws?.close());
    _ws = null;
    _failInFlight('connexion au serveur fermée');
  }

  void _failInFlight(String why) {
    for (final p in _pending.values) {
      p.timer.cancel();
      if (!p.completer.isCompleted) {
        p.completer.completeError(CallError(why));
      }
    }
    _pending.clear();
    for (final d in _downloads.values) {
      if (!d.done.isCompleted) {
        d.done.completeError(CallError(why));
      }
    }
    _downloads.clear();
    _polling = false;
    _syncing = false;
  }

  void _onClosed(int gen, Completer<Map<String, Object?>> first, String? why) {
    if (gen != _generation) {
      return;
    }
    if (!first.isCompleted) {
      first.completeError(NetworkFailure(why?.isNotEmpty == true ? why! : 'connexion fermée par le serveur'));
      return;
    }
    _dropLink(why);
  }

  void _dropLink(String? why) {
    _closeSocket();
    if (_token != null && !_paused) {
      _setState(LinkState(LinkPhase.offline, reason: why?.isNotEmpty == true ? why : 'connexion perdue'));
      _scheduleRetry();
    }
  }

  // ---- Réception ---------------------------------------------------------------------------

  void _onData(int gen, Object? data, Completer<Map<String, Object?>> first) {
    if (gen != _generation) {
      return;
    }
    if (data is String) {
      final Map<String, Object?> msg;
      try {
        msg = (jsonDecode(data) as Map).cast<String, Object?>();
      } catch (_) {
        return;
      }
      if (!first.isCompleted) {
        first.complete(msg);
        return;
      }
      _onMessage(msg);
    } else if (data is List<int>) {
      final b = data is Uint8List ? data : Uint8List.fromList(data);
      if (b.isEmpty) {
        return;
      }
      switch (b[0]) {
        case BinaryKind.liveFrame || BinaryKind.playbackFrame:
          final f = CameraFrame.parse(b);
          if (f != null) {
            _frames.add(f);
          }
        case BinaryKind.liveAudio || BinaryKind.playbackAudio:
          final a = AudioChunk.parse(b);
          if (a != null) {
            _audio.add(a);
          }
        case BinaryKind.fileChunk:
          final c = FileChunk.parse(b);
          if (c != null) {
            _onChunk(c);
          }
      }
    }
  }

  void _onMessage(Map<String, Object?> msg) {
    switch (msg['t']) {
      case 'reply':
        final p = _pending.remove(msg['id']);
        if (p == null) {
          return;
        }
        p.timer.cancel();
        final err = msg['err'];
        if (err is String) {
          p.completer.completeError(CallError(err));
        } else {
          p.completer.complete(msg['ok']);
        }
      case 'values':
        final p = _pending.remove(msg['id']);
        p?.timer.cancel();
        p?.completer.complete(msg['values']);
      case 'event':
        _onEvent(msg['event']);
      case 'closed':
        final reason = msg['reason'] is String ? msg['reason'] as String : 'Session terminée';
        unawaited(_endSession(reason));
    }
  }

  void _onEvent(Object? event) {
    final String kind = switch (event) {
      String s => s,
      Map m when m.isNotEmpty => '${m.keys.first}',
      _ => '',
    };
    switch (kind) {
      case 'Device' || 'Removed' || 'Cameras':
        _soon ??= Timer(const Duration(milliseconds: 150), () {
          _soon = null;
          unawaited(refresh());
        });
      case 'Alert':
        unawaited(syncJournal());
      case 'AlertsCleared':
        journalLoaded = false;
        unawaited(syncJournal());
    }
  }

  // ---- Appels et lectures ------------------------------------------------------------------

  void _sendJson(Map<String, Object?> msg) {
    final ws = _ws;
    if (ws != null) {
      ws.send(jsonEncode(msg));
    }
  }

  Future<Object?> _request(int id, Map<String, Object?> msg, Duration timeout) {
    if (_ws == null || !online) {
      return Future.error(CallError('Pas connecté au serveur'));
    }
    final c = Completer<Object?>();
    _pending[id] = _Pending(
      c,
      Timer(timeout, () {
        final p = _pending.remove(id);
        if (p != null && !p.completer.isCompleted) {
          p.completer.completeError(_NoAnswer());
        }
      }),
    );
    _sendJson(msg);
    return c.future;
  }

  /// Appel d'une méthode du serveur (droit vérifié là-bas, auteur noté au journal).
  Future<Object?> call(String method, [List<Object?> args = const [], Duration timeout = const Duration(seconds: 20)]) {
    final id = _nextId++;
    return _request(id, ClientMsg.call(id, method, args), timeout);
  }

  /// Relit les appareils, les caméras et la session (seules les valeurs changées reviennent).
  Future<void> refresh() async {
    if (!online) {
      return;
    }
    if (_polling) {
      _pollAgain = true;
      return;
    }
    _polling = true;
    final gen = _generation;
    try {
      final keys = [
        for (final m in const ['devices_brief', 'cameras', 'session', 'freebox_paired', 'ha', 'ha_devices', 'native']) GetKey(m, const [], _hashes[m] ?? 0),
      ];
      final id = _nextId++;
      final values = await _request(id, ClientMsg.get(id, keys), const Duration(seconds: 20));
      var changed = false;
      for (final v in values is List ? values : const []) {
        if (v is! Map || v['index'] is! num) {
          continue;
        }
        final key = keys[(v['index'] as num).toInt()].method;
        final value = v['value'];
        if (value is Map && value.containsKey('__error')) {
          continue;
        }
        if (v['hash'] is num) {
          _hashes[key] = (v['hash'] as num).toInt();
        }
        changed |= _apply(key, value);
      }
      if (changed) {
        _notify();
      }
    } on _NoAnswer {
      // Canal mort sans être fermé (réseau changé, serveur figé) : un navigateur ne le dit pas.
      if (gen == _generation) {
        _dropLink('le serveur ne répond plus');
      }
    } catch (_) {
      // Connexion perdue : la reconnexion relira tout.
    } finally {
      _polling = false;
      if (_pollAgain) {
        _pollAgain = false;
        unawaited(refresh());
      }
    }
  }

  bool _apply(String key, Object? value) {
    switch (key) {
      case 'devices_brief':
        devices = [for (final d in value is List ? value : const []) if (d is Map) DeviceBrief.fromJson(d.cast<String, Object?>())];
        devicesLoaded = true;
        return true;
      case 'cameras':
        cameras = [for (final c in value is List ? value : const []) if (c is Map) CameraInfo.fromJson(c.cast<String, Object?>())];
        camerasLoaded = true;
        return true;
      case 'freebox_paired':
        freeboxPaired = value == true;
        return true;
      case 'ha':
        ha = HaView.fromJson(value);
        haSupported = true;
        return true;
      case 'native':
        nets = NetView.list(value);
        return true;
      case 'ha_devices':
        haDevices = [for (final d in value is List ? value : const []) if (d is Map) HaDevice.fromJson(d.cast<String, Object?>())];
        return true;
      case 'session':
        final w = welcome;
        if (w == null || value is! Map) {
          return false;
        }
        welcome = w.copyWith(
          user: value['user'] is String ? value['user'] as String : null,
          perms: value['perms'] is List ? [for (final p in value['perms'] as List) if (p is String) p] : null,
          defaultCredentials: value['default_credentials'] is bool ? value['default_credentials'] as bool : null,
        );
        return true;
    }
    return false;
  }

  /// Recopie les nouvelles entrées du journal.
  Future<void> syncJournal() async {
    if (!online) {
      return;
    }
    if (_syncing) {
      _syncAgain = true;
      return;
    }
    _syncing = true;
    try {
      final r = await call('journal_sync', [
        {'after': journalLoaded ? journalLastId : 0, 'limit': 300},
      ]);
      if (r is! Map) {
        return;
      }
      final d = JournalDelta.fromJson(r.cast<String, Object?>());
      if (d.reset) {
        journal
          ..clear()
          ..addAll(d.entries);
        if (!journalLoaded) {
          // Première copie : ce qu'elle contient est déjà connu (pas de rafale d'alertes).
          alertsSeen = d.lastId;
        }
      } else {
        final ids = {for (final e in d.entries) e.id};
        journal.removeWhere((e) => ids.contains(e.id));
        journal.addAll(d.entries);
        journal.sort((a, b) => b.id.compareTo(a.id));
        if (journal.length > 500) {
          journal.removeRange(500, journal.length);
        }
      }
      journalLastId = d.lastId;
      journalLoaded = true;
      journalRevision++;
      _notify();
    } catch (_) {
      // Réessayé au prochain événement ou à la reconnexion.
    } finally {
      _syncing = false;
      if (_syncAgain) {
        _syncAgain = false;
        unawaited(syncJournal());
      }
    }
  }

  /// L'onglet Journal est affiché : les alertes sont lues.
  void markAlertsSeen() {
    if (journalLastId > alertsSeen) {
      alertsSeen = journalLastId;
      _notify();
    }
  }

  // ---- Appareils ---------------------------------------------------------------------------

  Future<void> power(String id, bool on, String dp) async {
    await call('power', [id, on, dp]);
    _refreshSoon();
  }

  Future<void> setDps(String id, Map<String, Object?> dps) async {
    await call('set_dps', [id, dps]);
    _refreshSoon();
  }

  // ---- Intégrations Home Assistant ---------------------------------------------------------

  /// Envoie une commande. Une question en retour : le serveur n'a rien fait, il faut la poser puis
  /// rappeler avec `confirmed`.
  Future<String?> haSet(String id, String entity, String key, Object? value, {bool confirmed = false}) async {
    final r = await call('ha_set', [id, entity, key, value, confirmed]);
    _refreshSoon();
    return r is String ? r : null;
  }

  Future<String?> haPower(String id, bool on, {bool confirmed = false}) async {
    final r = await call('ha_power', [id, on, confirmed]);
    _refreshSoon();
    return r is String ? r : null;
  }

  /// Une étape de formulaire peut attendre l'appareil (bouton à presser) ou télécharger ce qu'il
  /// faut à l'intégration : délai large.
  Future<HaForm> haOpen(Map<String, Object?> what) async => HaForm.fromJson(await call('ha_open', [what], const Duration(minutes: 5)));
  Future<HaForm> haNext(String flow, Object? input) async {
    final form = HaForm.fromJson(await call('ha_next', [flow, input], const Duration(minutes: 5)));
    _refreshSoon();
    return form;
  }

  void _refreshSoon() {
    _soon ??= Timer(const Duration(milliseconds: 150), () {
      _soon = null;
      unawaited(refresh());
    });
  }

  // ---- Caméras -----------------------------------------------------------------------------

  /// Caméras regardées par une partie de l'interface (`owner`) ; le serveur reçoit la réunion de
  /// toutes les demandes (largeur la plus grande, HD si l'une la veut).
  void setWatch(String owner, List<WatchCam> cams) {
    if (cams.isEmpty) {
      _watchers.remove(owner);
    } else {
      _watchers[owner] = cams;
    }
    final merged = <String, WatchCam>{};
    for (final list in _watchers.values) {
      for (final c in list) {
        final key = '${c.playback}:${c.id}';
        final prev = merged[key];
        merged[key] = prev == null
            ? c
            : WatchCam(
                c.id,
                maxWidth: (prev.maxWidth == 0 || c.maxWidth == 0) ? 0 : (prev.maxWidth > c.maxWidth ? prev.maxWidth : c.maxWidth),
                want: (prev.want == Quality.main || c.want == Quality.main) ? Quality.main : Quality.sub,
                playback: c.playback,
              );
      }
    }
    final next = merged.values.toList();
    if (listEquals(next, _watch)) {
      return;
    }
    _watch = List.unmodifiable(next);
    if (online) {
      _sendJson(ClientMsg.watch(_watch));
    }
  }

  /// Image affichée : le serveur peut envoyer la suivante (le débit suit ce que l'app affiche).
  void ackFrame(String cam, {bool playback = false}) {
    if (online) {
      _sendJson(ClientMsg.frameAck(cam, playback));
    }
  }

  Future<void> cameraMove(String id, double pan, double tilt) => call('camera_move', [id, pan, tilt]);
  Future<void> cameraStop(String id) => call('camera_stop', [id]);
  Future<void> cameraHome(String id) => call('camera_home', [id]);
  Future<void> cameraGotoPreset(String id, String token) => call('camera_goto_preset', [id, token]);

  /// Son du direct, ou de la relecture (envoyé sur le canal tant qu'il est demandé).
  Future<void> listen(String id, bool on, {bool playback = false}) => call('listen', [id, playback, on]);

  /// Capture prise par le serveur, puis téléchargée.
  Future<SavedFile> snapshot(String id) async {
    final path = await call('camera_snapshot', [id], const Duration(seconds: 30));
    if (path is! String) {
      throw CallError('Capture impossible');
    }
    return download(path, 'captures');
  }

  // ---- Enregistrements ---------------------------------------------------------------------

  static String _utc(DateTime t) => t.toUtc().toIso8601String();
  static String _ymd(DateTime d) => '${d.year.toString().padLeft(4, '0')}-${d.month.toString().padLeft(2, '0')}-${d.day.toString().padLeft(2, '0')}';

  Future<RecordingInfo> recording() async => RecordingInfo.fromJson(await call('recording'));

  /// Un changement de dossier ou de taille peut relire ou effacer beaucoup de fichiers.
  Future<RecordingInfo> setRecording(Map<String, Object?> settings) async => RecordingInfo.fromJson(await call('set_recording', [settings], const Duration(minutes: 5)));
  Future<void> setCameraRecord(String id, Map<String, Object?> config) => call('set_camera_record', [id, config]);
  Future<void> deleteRecordings(String folder) => call('rec_delete', [folder, null], const Duration(minutes: 5));

  /// Parmi ces jours, ceux qui ont de la vidéo.
  Future<Set<DateTime>> recordingDays(String id, List<DateTime> days) async {
    final r = await call('rec_days', [id, [for (final d in days) _ymd(d)]]);
    final found = {for (final e in r is List ? r : const []) if (e is List && e.length == 2 && e[1] == true) e[0]};
    return {for (final d in days) if (found.contains(_ymd(d))) d};
  }

  Future<List<Clip>> recordingDay(String id, DateTime day) async => Clip.listOf(await call('rec_day', [id, _ymd(day)]));

  Future<Uint8List?> recordingThumbnail(String id, DateTime at, int width, int height) async {
    final r = await call('rec_thumbnail', [id, _utc(at), width, height], const Duration(seconds: 40));
    final jpeg = r is Map ? r['jpeg'] : null;
    return jpeg is String ? base64Decode(jpeg) : null;
  }

  Future<void> playRecording(String id, DateTime start, DateTime end) => call('rec_play', [id, _utc(start), _utc(end)]);
  Future<void> pausePlayback(String id) => call('camera_pause_playback', [id]);
  Future<void> stopPlayback(String id) => call('camera_stop_playback', [id]);
  Future<PlaybackInfo> playback(String id) async => PlaybackInfo.fromJson(await call('camera_playback', [id]));
  Future<void> exportRecording(String id, DateTime start, DateTime end) => call('rec_export', [id, _utc(start), _utc(end)]);

  // ---- Fichiers ----------------------------------------------------------------------------

  /// Télécharge un fichier du serveur (dossiers d'export et de capture seulement).
  Future<SavedFile> download(String serverPath, String folder) async {
    final file = await startDownload(folder, serverPath.split(RegExp(r'[\\/]')).last);
    // Le client choisit le numéro du transfert : ses morceaux peuvent arriver avant la réponse.
    final transfer = _nextId++;
    final dl = _Incoming(file);
    // Coupé avant la réponse du serveur, le transfert échoue sans que personne l'attende encore.
    dl.done.future.ignore();
    _downloads[transfer] = dl;
    try {
      final r = await call('download', [serverPath, transfer], const Duration(seconds: 60));
      dl.size = r is Map && r['size'] is num ? (r['size'] as num).toInt() : 0;
      _checkDownload(transfer);
      await dl.done.future.timeout(const Duration(minutes: 3));
      return await file.finish();
    } catch (e) {
      _downloads.remove(transfer);
      await file.abandon();
      rethrow;
    }
  }

  void _onChunk(FileChunk c) {
    final dl = _downloads[c.transfer];
    if (dl == null) {
      return;
    }
    try {
      dl.file.write(c.offset, c.data);
      dl.received += c.data.length;
    } catch (e) {
      _downloads.remove(c.transfer);
      if (!dl.done.isCompleted) {
        dl.done.completeError(CallError('Fichier impossible à enregistrer sur cet appareil'));
      }
      return;
    }
    _checkDownload(c.transfer);
  }

  void _checkDownload(int transfer) {
    final dl = _downloads[transfer];
    final size = dl?.size;
    if (dl == null || size == null || dl.received < size) {
      return;
    }
    _downloads.remove(transfer);
    dl.done.complete();
  }

  // ---- Alertes, app fermée -----------------------------------------------------------------

  /// Relit l'état des alertes, et remet d'accord le navigateur et le serveur.
  Future<void> syncAlerts({bool loggedIn = false}) async {
    try {
      final wish = await store.loadAlerts();
      alertsBlock = await alerts.blocked();
      alertsChecked = true;
      final now = await alerts.current();
      alertsView = AlertsView.of(await call('push_state', [now?.endpoint]));
      _notify();
      final view = alertsView;
      if (wish == null || view == null || alertsBlock != null || view.current != null) {
        return;
      }
      if (now?.endpoint != wish.endpoint || loggedIn) {
        // Abonnement renouvelé par le navigateur, ou session rouverte par mot de passe (la
        // précédente, fermée d'ailleurs, a emporté les alertes de cet appareil) : on les remet.
        await _subscribe(AlertLevel.of(wish.level), await alerts.enable(view.key));
      } else {
        // Retiré depuis un autre appareil.
        await store.saveAlerts(null);
        await alerts.disable();
      }
    } on CallError {
      // Serveur plus ancien, ou coupure : l'état sera relu.
    } on AlertsFailure {
      // Le navigateur ne veut plus : la page Alertes le montre.
    }
  }

  Future<void> _subscribe(AlertLevel level, PushKeys k) async {
    alertsView = AlertsView.of(await call('push_subscribe', [
      {'endpoint': k.endpoint, 'p256dh': k.p256dh, 'auth': k.auth},
      level.wire,
    ]));
    await store.saveAlerts(AlertsWish(k.endpoint, level.wire));
    _notify();
  }

  /// Active les alertes sur cet appareil, ou change ce qu'il reçoit. À appeler depuis un appui.
  Future<void> enableAlerts(AlertLevel level) async {
    final key = alertsView?.key;
    if (key == null) {
      throw CallError('Pas connecté au serveur');
    }
    try {
      await _subscribe(level, await alerts.enable(key));
    } on AlertsFailure catch (e) {
      alertsBlock = e.block ?? alertsBlock;
      _notify();
      rethrow;
    }
  }

  Future<void> disableAlerts() async {
    final mine = alertsView?.current;
    if (mine != null) {
      await removeAlertsDevice(mine.id);
    }
    await store.saveAlerts(null);
    await alerts.disable();
  }

  Future<void> removeAlertsDevice(String id) async {
    await call('push_remove', [id]);
    alertsView = AlertsView.of(await call('push_state', [(await alerts.current())?.endpoint]));
    _notify();
  }

  /// Une alerte pour cet appareil ; échoue si son service de notifications la refuse.
  Future<void> testAlert() async {
    final id = alertsView?.current?.id;
    Future<void> send() => call('push_test', [alertsView?.current?.id], const Duration(seconds: 40));
    try {
      await send();
    } on CallError {
      // Abonnement mort (le navigateur l'avait rompu) : renouvelé si possible, sinon montré coupé.
      await syncAlerts();
      final now = alertsView?.current?.id;
      if (now == null || now == id) {
        rethrow;
      }
      await send();
    }
  }

  // ---- Compte ------------------------------------------------------------------------------

  /// Change l'identifiant et le mot de passe (les autres sessions sont fermées).
  Future<void> changeCredentials(String current, String name, String password) async {
    await call('change_credentials', [current, name, password]);
    profile.user = name;
    await store.save(profile);
    unawaited(refresh());
  }

  // ---- Divers ------------------------------------------------------------------------------

  void _setState(LinkState s) {
    state = s;
    _notify();
  }

  void _notify() {
    if (!_disposed) {
      notifyListeners();
    }
  }

  @override
  void dispose() {
    _disposed = true;
    _retry?.cancel();
    _closeAgain?.cancel();
    _closeSocket();
    unawaited(_frames.close());
    unawaited(_audio.close());
    super.dispose();
  }
}
