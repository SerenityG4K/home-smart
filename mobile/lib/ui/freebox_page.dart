/// Freebox associée au serveur : connexion et débit, Wi-Fi, appareils du réseau, appels manqués,
/// redémarrage. L'association se fait depuis le client de bureau (la box demande une réponse sur
/// son écran).
library;

import 'dart:async';

import 'package:material_ui/material_ui.dart';

import '../api/client.dart';
import '../api/models.dart';
import 'common.dart';
import 'theme.dart';

/// Débit en cours (octets par seconde) : « 84,2 Mbit/s ».
String bitrate(int bytesPerSecond) {
  final b = bytesPerSecond * 8.0;
  if (b >= 1e9) {
    return '${fr(b / 1e9)} Gbit/s';
  }
  if (b >= 1e6) {
    return '${fr(b / 1e6, b >= 1e8 ? 0 : 1)} Mbit/s';
  }
  return '${fr(b / 1e3, 0)} kbit/s';
}

/// L'état de la box en une phrase.
String freeboxSentence(FreeboxInfo f) {
  if (f.revoked) {
    return 'Accès retiré : associe de nouveau la box depuis le PC';
  }
  if (f.rebooting) {
    return 'Redémarrage en cours';
  }
  if (!f.online) {
    return 'Ne répond pas';
  }
  return f.up ? 'Connectée à Internet' : 'Internet est coupé';
}

/// Carte de l'onglet Appareils ; ouvre la page.
class FreeboxCard extends StatelessWidget {
  const FreeboxCard({super.key, required this.client});
  final HomeSmartClient client;

  @override
  Widget build(BuildContext context) => Card(
        margin: EdgeInsets.zero,
        child: ListTile(
          key: const Key('freebox-card'),
          leading: const Icon(Icons.router_rounded, color: Palette.accent),
          title: const Text('Freebox', style: TextStyle(fontWeight: FontWeight.w700)),
          subtitle: const Text('Internet, Wi-Fi, appareils du réseau', style: TextStyle(color: Palette.muted)),
          trailing: const Icon(Icons.chevron_right_rounded, color: Palette.faint),
          onTap: () => Navigator.of(context).push(MaterialPageRoute<void>(builder: (_) => FreeboxPage(client: client))),
        ),
      );
}

class FreeboxPage extends StatefulWidget {
  const FreeboxPage({super.key, required this.client});
  final HomeSmartClient client;

  @override
  State<FreeboxPage> createState() => _FreeboxPageState();
}

class _FreeboxPageState extends State<FreeboxPage> {
  FreeboxInfo? _info;
  List<LanDevice> _devices = const [];
  Timer? _timer;
  int _ticks = 0;
  bool _reading = false;
  bool _busy = false;

  HomeSmartClient get client => widget.client;

  @override
  void initState() {
    super.initState();
    unawaited(_read());
    _timer = Timer.periodic(const Duration(seconds: 2), (_) => _read());
  }

  @override
  void dispose() {
    _timer?.cancel();
    super.dispose();
  }

  /// Lue seulement tant que la page est ouverte ; la liste des appareils, une fois sur cinq.
  Future<void> _read() async {
    if (_reading || !client.online) {
      return;
    }
    _reading = true;
    try {
      final info = FreeboxInfo.fromJson(await client.call('freebox'));
      final devices = _ticks % 5 == 0 ? LanDevice.list(await client.call('freebox_devices')) : null;
      _ticks++;
      if (mounted) {
        setState(() {
          _info = info;
          _devices = devices ?? _devices;
        });
      }
    } on CallError {
      // Connexion perdue : le bandeau le dit déjà, la prochaine lecture reprendra.
    } finally {
      _reading = false;
    }
  }

  Future<void> _send(String method, List<Object?> args, String done) async {
    setState(() => _busy = true);
    try {
      await client.call(method, args, const Duration(seconds: 40));
      if (mounted) {
        toast(context, done);
      }
    } on CallError catch (e) {
      if (mounted) {
        toast(context, e.message);
      }
    }
    if (mounted) {
      setState(() => _busy = false);
      await _read();
    }
  }

  Future<void> _wifi(bool on) async {
    if (!on &&
        !await confirm(
          context,
          title: 'Couper le Wi-Fi ?',
          message: 'Ce téléphone, les prises, les lampes et les caméras sans fil n\'auront plus de réseau. Pour le rallumer, il faudra un ordinateur branché à la box par câble.',
          action: 'Couper le Wi-Fi',
          danger: true,
        )) {
      return;
    }
    await _send('freebox_wifi', [on], on ? 'Wi-Fi allumé' : 'Wi-Fi coupé');
  }

  Future<void> _reboot() async {
    final ok = await confirm(
      context,
      title: 'Redémarrer la Freebox ?',
      message: 'Internet, le Wi-Fi et le téléphone fixe seront coupés pendant quelques minutes.',
      action: 'Redémarrer',
      danger: true,
    );
    if (ok) {
      await _send('freebox_reboot', const [], 'La Freebox redémarre');
    }
  }

  @override
  Widget build(BuildContext context) => ListenableBuilder(
        listenable: client,
        builder: (context, _) => Scaffold(
          appBar: AppBar(title: const Text('Freebox', style: TextStyle(fontWeight: FontWeight.w700))),
          body: Column(children: [
            SessionBanners(client: client),
            Expanded(child: _info == null ? const Waiting('Lecture de la Freebox…') : _content(_info!)),
          ]),
        ),
      );

  Widget _content(FreeboxInfo f) {
    final mayChange = client.can(Perm.settings) && f.canChange && f.online && !f.rebooting && !_busy;
    final active = [for (final d in _devices) if (d.active) d];
    return ListView(
      padding: const EdgeInsets.fromLTRB(14, 12, 14, 24),
      children: [
        Text(freeboxSentence(f), style: const TextStyle(fontSize: 20, fontWeight: FontWeight.w700)),
        if (f.model.isNotEmpty) Text(f.model, style: const TextStyle(color: Palette.muted)),
        const SizedBox(height: 14),
        if (f.online)
          Card(
            margin: EdgeInsets.zero,
            child: Padding(
              padding: const EdgeInsets.all(16),
              child: Row(children: [
                _Rate(icon: Icons.arrow_downward_rounded, label: 'Réception', value: bitrate(f.rateDown)),
                _Rate(icon: Icons.arrow_upward_rounded, label: 'Envoi', value: bitrate(f.rateUp)),
              ]),
            ),
          ),
        const SizedBox(height: 10),
        Card(
          margin: EdgeInsets.zero,
          child: Column(children: [
            if (f.wifi != null)
              SwitchListTile(
                key: const Key('freebox-wifi'),
                title: const Text('Wi-Fi de la box'),
                subtitle: Text(
                  f.wifiPlannedOff ? 'Coupé en ce moment par sa programmation' : (f.wifi! ? 'Allumé' : 'Coupé'),
                  style: const TextStyle(color: Palette.muted),
                ),
                value: f.wifi!,
                onChanged: mayChange ? _wifi : null,
              ),
            ListTile(
              key: const Key('freebox-reboot'),
              title: const Text('Redémarrer la Freebox'),
              trailing: const Icon(Icons.restart_alt_rounded),
              enabled: mayChange,
              onTap: _reboot,
            ),
            if (f.online && !f.canChange)
              const Padding(
                padding: EdgeInsets.fromLTRB(16, 0, 16, 14),
                child: Text(
                  'Pour changer le Wi-Fi ou redémarrer d\'ici, donne à HomeSmart la permission « Modification des réglages de la Freebox » dans Freebox OS › Gestion des accès › Applications.',
                  style: TextStyle(color: Palette.muted, fontSize: 13),
                ),
              ),
          ]),
        ),
        if (f.missedCalls > 0) ...[
          const SizedBox(height: 10),
          Card(
            margin: EdgeInsets.zero,
            child: ListTile(
              leading: const Icon(Icons.phone_missed_rounded, color: Palette.crit),
              title: Text(f.missedCalls == 1 ? '1 appel manqué' : '${f.missedCalls} appels manqués'),
              trailing: TextButton(
                onPressed: client.can(Perm.control) && f.online && !_busy ? () => _send('freebox_calls_read', const [], 'Appels marqués comme lus') : null,
                child: const Text('Marquer comme lus'),
              ),
            ),
          ),
        ],
        Padding(
          padding: const EdgeInsets.fromLTRB(4, 18, 4, 8),
          child: Text(
            f.devicesError ?? 'Appareils connectés (${f.devicesActive})',
            style: const TextStyle(color: Palette.muted, fontWeight: FontWeight.w600),
          ),
        ),
        if (active.isNotEmpty)
          Card(
            margin: EdgeInsets.zero,
            child: Column(children: [
              for (final d in active)
                ListTile(
                  dense: true,
                  title: Text(d.name, style: const TextStyle(fontSize: 15)),
                  subtitle: d.vendor.isEmpty || d.name.contains(d.vendor) ? null : Text(d.vendor, style: const TextStyle(color: Palette.faint)),
                  trailing: Text(d.ip, style: const TextStyle(color: Palette.muted, fontSize: 13)),
                ),
            ]),
          ),
      ],
    );
  }
}

class _Rate extends StatelessWidget {
  const _Rate({required this.icon, required this.label, required this.value});
  final IconData icon;
  final String label;
  final String value;

  @override
  Widget build(BuildContext context) => Expanded(
        child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
          Row(children: [
            Icon(icon, size: 16, color: Palette.muted),
            const SizedBox(width: 6),
            Text(label, style: const TextStyle(color: Palette.muted)),
          ]),
          const SizedBox(height: 4),
          Text(value, style: const TextStyle(fontSize: 19, fontWeight: FontWeight.w700)),
        ]),
      );
}
