/// Compte : identifiant, serveur, empreinte retenue, changement des identifiants, déconnexion.
library;

import 'package:material_ui/material_ui.dart';

import '../api/client.dart';
import '../platform/platform.dart';
import 'alerts_page.dart';
import 'common.dart';
import 'theme.dart';

class AccountPage extends StatelessWidget {
  const AccountPage({super.key, required this.client});
  final HomeSmartClient client;

  @override
  Widget build(BuildContext context) {
    final w = client.welcome;
    final pin = client.pin;
    return ListView(padding: const EdgeInsets.only(bottom: 28), children: [
      PageTitle('Compte', sentence: (w?.user ?? client.profile.user, w == null ? '' : ' sur ${w.server.host}${w.server.demo ? ' (démonstration)' : ''}')),
      Padding(
        padding: const EdgeInsets.fromLTRB(16, 18, 16, 0),
        child: Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
          Card(
            child: Padding(padding: const EdgeInsets.symmetric(vertical: 8), child: Column(children: [
              if (client.alertsView != null)
                ListTile(
                  key: const Key('alerts'),
                  leading: Icon(client.alertsView!.current == null ? Icons.notifications_none_rounded : Icons.notifications_active_rounded,
                      color: client.alertsView!.current == null ? Palette.muted : Palette.accent),
                  title: const Text('Alertes'),
                  subtitle: Text(
                    client.alertsView!.current == null
                        ? (client.alertsBlock == AlertsBlock.native ? 'Être prévenu quand l\'app est fermée' : 'Cet appareil n\'est pas prévenu quand l\'app est fermée')
                        : 'Cet appareil est prévenu : ${client.alertsView!.current!.level.label.toLowerCase()}',
                    style: const TextStyle(color: Palette.muted),
                  ),
                  trailing: const Icon(Icons.chevron_right_rounded, color: Palette.faint),
                  onTap: () => Navigator.push(context, MaterialPageRoute<void>(builder: (_) => AlertsPage(client: client))),
                ),
              ListTile(
                key: const Key('change-credentials'),
                leading: const Icon(Icons.password_rounded),
                title: const Text('Identifiant et mot de passe'),
                subtitle: client.welcome?.defaultCredentials ?? false
                    ? const Text('admin / admin : à changer', style: TextStyle(color: Palette.crit))
                    : const Text('Les changer ferme les autres sessions', style: TextStyle(color: Palette.muted)),
                trailing: const Icon(Icons.chevron_right_rounded, color: Palette.faint),
                enabled: client.online,
                onTap: () => _changeCredentials(context),
              ),
              if (w != null)
                ListTile(
                  key: const Key('mfa-status'),
                  leading: Icon(w.mfa ? Icons.phonelink_lock_rounded : Icons.no_encryption_rounded, color: w.mfa ? Palette.accent : Palette.warn),
                  title: Text(w.mfa ? 'Double authentification activée' : 'Double authentification pas activée'),
                  subtitle: Text(
                    w.mfa
                        ? 'Un code à 6 chiffres est demandé à chaque connexion par mot de passe.'
                        : 'Ce compte est refusé depuis Internet. Active-la dans la page d\'administration web du serveur (/admin).',
                    style: const TextStyle(color: Palette.muted),
                  ),
                ),
            ])),
          ),
          const SizedBox(height: 14),
          Card(
            child: ExpansionTile(
              key: const Key('details'),
              shape: const Border(),
              collapsedIconColor: Palette.faint,
              iconColor: Palette.muted,
              leading: const Icon(Icons.dns_rounded, color: Palette.muted),
              title: const Text('Serveur et connexion'),
              subtitle: Text(w == null ? client.profile.server : 'HomeSmart ${w.server.version}', style: const TextStyle(color: Palette.muted)),
              childrenPadding: const EdgeInsets.fromLTRB(16, 0, 16, 16),
              expandedCrossAxisAlignment: CrossAxisAlignment.start,
              children: [
                _detail('Adresse', client.endpoint?.display ?? client.profile.server),
                if (w != null) _detail('Session', '${w.session}, ${client.clientName}'),
                if (pin != null) _detail('Empreinte du certificat retenue', fingerprintLines(pin), mono: true),
              ],
            ),
          ),
          const SizedBox(height: 22),
          TextButton.icon(
            key: const Key('logout'),
            style: TextButton.styleFrom(minimumSize: const Size.fromHeight(48), foregroundColor: Palette.crit),
            onPressed: () async {
              if (await confirm(context, title: 'Se déconnecter ?', message: 'La session de cet appareil est fermée sur le serveur, et il ne reçoit plus d\'alertes.', action: 'Se déconnecter')) {
                await client.logout();
              }
            },
            icon: const Icon(Icons.logout_rounded),
            label: const Text('Se déconnecter'),
          ),
        ]),
      ),
    ]);
  }

  static Widget _detail(String label, String value, {bool mono = false}) => Padding(
        padding: const EdgeInsets.only(top: 10),
        child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
          Text(label, style: const TextStyle(color: Palette.muted, fontSize: 13)),
          const SizedBox(height: 2),
          SelectableText(value, style: TextStyle(fontSize: mono ? 12 : 14, fontFamily: mono ? 'monospace' : null)),
        ]),
      );

  Future<void> _changeCredentials(BuildContext context) async {
    final current = TextEditingController();
    final name = TextEditingController(text: client.welcome?.user ?? '');
    final password = TextEditingController();
    final again = TextEditingController();
    String? error;
    await showDialog<void>(
      context: context,
      builder: (c) => StatefulBuilder(
        builder: (c, setState) => AlertDialog(
          title: const Text('Identifiants'),
          content: SingleChildScrollView(
            child: Column(mainAxisSize: MainAxisSize.min, children: [
              TextField(controller: current, obscureText: true, decoration: const InputDecoration(labelText: 'Mot de passe actuel')),
              const SizedBox(height: 10),
              TextField(controller: name, autocorrect: false, decoration: const InputDecoration(labelText: 'Nouvel identifiant')),
              const SizedBox(height: 10),
              TextField(controller: password, obscureText: true, decoration: const InputDecoration(labelText: 'Nouveau mot de passe (10 caractères au moins)')),
              const SizedBox(height: 10),
              TextField(controller: again, obscureText: true, decoration: const InputDecoration(labelText: 'Encore une fois')),
              if (error != null) ...[
                const SizedBox(height: 12),
                Text(error!, style: const TextStyle(color: Palette.crit)),
              ],
              const SizedBox(height: 8),
              const Text('Les autres sessions de ce compte seront fermées.', style: TextStyle(color: Palette.faint, fontSize: 12)),
            ]),
          ),
          actions: [
            TextButton(onPressed: () => Navigator.pop(c), child: const Text('Annuler')),
            FilledButton(
              onPressed: () async {
                if (password.text != again.text) {
                  setState(() => error = 'Les deux mots de passe diffèrent');
                  return;
                }
                try {
                  await client.changeCredentials(current.text, name.text.trim(), password.text);
                  if (c.mounted) {
                    Navigator.pop(c);
                  }
                  if (context.mounted) {
                    toast(context, 'Identifiants changés');
                  }
                } on CallError catch (e) {
                  setState(() => error = e.message);
                }
              },
              child: const Text('Changer'),
            ),
          ],
        ),
      ),
    );
    for (final t in [current, name, password, again]) {
      t.dispose();
    }
  }
}
