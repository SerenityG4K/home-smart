/// Alertes reçues app fermée : les activer sur cet appareil, choisir lesquelles, les essayer, voir
/// les autres appareils prévenus.
library;

import 'package:material_ui/material_ui.dart';

import '../api/alerts.dart';
import '../api/client.dart';
import '../platform/platform.dart';
import 'common.dart';
import 'theme.dart';

class AlertsPage extends StatefulWidget {
  const AlertsPage({super.key, required this.client});
  final HomeSmartClient client;

  @override
  State<AlertsPage> createState() => _AlertsPageState();
}

class _AlertsPageState extends State<AlertsPage> {
  bool _busy = false;

  HomeSmartClient get client => widget.client;

  @override
  void initState() {
    super.initState();
    client.syncAlerts();
  }

  Future<void> _run(Future<void> Function() f, [String? done]) async {
    if (_busy) {
      return;
    }
    setState(() => _busy = true);
    String? said = done;
    try {
      await f();
    } on CallError catch (e) {
      said = e.message;
    } on AlertsFailure catch (e) {
      // Une raison durable est expliquée par la page elle-même.
      said = e.block == null ? e.message : null;
    }
    if (mounted) {
      setState(() => _busy = false);
      if (said != null) {
        toast(context, said);
      }
    }
  }

  @override
  Widget build(BuildContext context) => Scaffold(
        appBar: AppBar(title: const Text('Alertes')),
        body: ListenableBuilder(
          listenable: client,
          builder: (context, _) {
            final view = client.alertsView;
            if (view == null || !client.alertsChecked) {
              return Waiting(client.online ? 'Lecture des alertes…' : 'Connexion au serveur…');
            }
            final block = client.alertsBlock;
            return Center(
              child: ConstrainedBox(
                constraints: const BoxConstraints(maxWidth: 720),
                child: ListView(padding: const EdgeInsets.fromLTRB(14, 12, 14, 24), children: [
                  block == null ? _switch(view) : _blocked(block),
                  if (block == null && view.current != null) ...[
                    const SizedBox(height: 14),
                    _levels(view.current!),
                    const SizedBox(height: 14),
                    OutlinedButton.icon(
                      key: const Key('alerts-test'),
                      style: OutlinedButton.styleFrom(minimumSize: const Size.fromHeight(48), side: const BorderSide(color: Palette.line)),
                      onPressed: _busy ? null : () => _run(client.testAlert, 'Alerte d\'essai envoyée'),
                      icon: const Icon(Icons.notifications_active_rounded),
                      label: const Text('Envoyer une alerte d\'essai'),
                    ),
                  ],
                  ..._others(view),
                  const SizedBox(height: 18),
                  const Text(
                    'Chaque alerte part de ta maison déjà chiffrée. Apple, Google ou Mozilla la transportent jusqu\'à l\'appareil, sans pouvoir la lire.',
                    style: TextStyle(color: Palette.faint, fontSize: 13),
                  ),
                ]),
              ),
            );
          },
        ),
      );

  Widget _switch(AlertsView view) => Card(
        child: SwitchListTile(
          key: const Key('alerts-on'),
          contentPadding: const EdgeInsets.symmetric(horizontal: 16, vertical: 6),
          value: view.current != null,
          onChanged: _busy || !client.online ? null : (on) => _run(() => on ? client.enableAlerts(AlertLevel.critical) : client.disableAlerts()),
          title: const Text('Prévenir cet appareil'),
          subtitle: const Text('Même quand HomeSmart est fermé', style: TextStyle(color: Palette.muted)),
        ),
      );

  Widget _levels(AlertsDevice d) => Card(
        child: RadioGroup<AlertLevel>(
          groupValue: d.level,
          onChanged: (l) => l == null ? null : _run(() => client.enableAlerts(l)),
          child: Column(children: [
            for (final (i, l) in AlertLevel.values.indexed) ...[
              if (i > 0) const Divider(),
              RadioListTile<AlertLevel>(
                key: Key('alerts-${l.wire}'),
                value: l,
                enabled: !_busy && client.online,
                title: Text(l.label),
                subtitle: Text(l.detail, style: const TextStyle(color: Palette.muted, fontSize: 13)),
              ),
            ],
          ]),
        ),
      );

  List<Widget> _others(AlertsView view) {
    final others = view.devices.where((d) => !d.current).toList();
    if (others.isEmpty) {
      return const [];
    }
    return [
      const Padding(padding: EdgeInsets.fromLTRB(4, 22, 4, 8), child: Text('Autres appareils prévenus', style: TextStyle(color: Palette.muted, fontWeight: FontWeight.w600))),
      Card(
        child: Column(children: [
          for (final (i, d) in others.indexed) ...[
            if (i > 0) const Divider(),
            ListTile(
              leading: const Icon(Icons.notifications_rounded),
              title: Text(d.client),
              subtitle: Text(
                [d.level.label, if (d.last != null) 'dernière alerte le ${two(d.last!.day)}/${two(d.last!.month)} à ${two(d.last!.hour)}:${two(d.last!.minute)}'].join(', '),
                style: const TextStyle(color: Palette.muted, fontSize: 13),
              ),
              trailing: IconButton(
                tooltip: 'Ne plus prévenir',
                icon: const Icon(Icons.close_rounded),
                onPressed: _busy || !client.online
                    ? null
                    : () async {
                        if (await confirm(context, title: 'Ne plus prévenir cet appareil ?', message: '${d.client} ne recevra plus les alertes de la maison.', action: 'Ne plus prévenir')) {
                          await _run(() => client.removeAlertsDevice(d.id));
                        }
                      },
              ),
            ),
          ],
        ]),
      ),
    ];
  }

  Widget _blocked(AlertsBlock block) {
    final address = client.endpoint?.display ?? client.profile.server;
    final (icon, title, steps) = switch (block) {
      AlertsBlock.native => (
          Icons.install_mobile_rounded,
          'Les alertes passent par l\'app web',
          [
            'Ouvre $address/app dans le navigateur de cet appareil.',
            'Ajoute la page à l\'écran d\'accueil (menu du navigateur ou bouton Partager).',
            'Ouvre-la depuis son icône : Compte, puis Alertes.',
          ],
        ),
      AlertsBlock.install => (
          Icons.add_to_home_screen_rounded,
          'Pose d\'abord HomeSmart sur l\'écran d\'accueil',
          [
            'Appuie sur Partager, dans la barre de Safari.',
            'Choisis « Sur l\'écran d\'accueil », puis « Ajouter ».',
            'Ouvre HomeSmart depuis son icône : Compte, puis Alertes.',
          ],
        ),
      AlertsBlock.certificate => (
          Icons.gpp_maybe_rounded,
          'Il faut un certificat reconnu',
          [
            'Ce navigateur ne reconnaît pas le certificat du serveur : il refuse les notifications. Le reste de l\'app fonctionne.',
            'Donne un nom de domaine au serveur et un certificat Let\'s Encrypt : l\'installateur s\'en charge (sudo ./install.sh, « Reconfigurer »).',
            'Rouvre ensuite l\'app par cette nouvelle adresse.',
          ],
        ),
      AlertsBlock.denied => (
          Icons.notifications_off_rounded,
          'Notifications refusées pour HomeSmart',
          [
            'iPhone : Réglages, Notifications, HomeSmart, « Autoriser les notifications ».',
            'Android et ordinateur : réglages du site dans le navigateur (icône à gauche de l\'adresse), Notifications, « Autoriser ».',
            'Reviens ensuite sur cette page.',
          ],
        ),
      AlertsBlock.browser => (
          Icons.browser_not_supported_rounded,
          'Ce navigateur ne reçoit pas de notifications',
          [
            'Sur iPhone et iPad : iOS 16.4 ou plus récent.',
            'Ailleurs : Chrome, Edge, Firefox ou Safari à jour, hors navigation privée.',
          ],
        ),
    };
    return Card(
      key: Key('alerts-${block.name}'),
      child: Padding(
        padding: const EdgeInsets.all(18),
        child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
          Row(children: [
            Icon(icon, color: Palette.accent),
            const SizedBox(width: 12),
            Expanded(child: Text(title, style: const TextStyle(fontSize: 17, fontWeight: FontWeight.w700))),
          ]),
          const SizedBox(height: 12),
          for (final s in steps) Padding(padding: const EdgeInsets.only(bottom: 8), child: SelectableText(s, style: const TextStyle(color: Palette.muted, height: 1.4))),
        ]),
      ),
    );
  }
}
