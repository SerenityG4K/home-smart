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
    return ListView(padding: const EdgeInsets.fromLTRB(14, 12, 14, 24), children: [
      Card(
        child: Column(children: [
          ListTile(leading: const Icon(Icons.person_rounded), title: Text(w?.user ?? client.profile.user), subtitle: const Text('Compte')),
          const Divider(),
          ListTile(
            leading: const Icon(Icons.dns_rounded),
            title: Text(client.endpoint?.display ?? client.profile.server),
            subtitle: Text(w == null ? 'Serveur' : 'Serveur ${w.server.host} · HomeSmart ${w.server.version}${w.server.demo ? ' · démonstration' : ''}'),
          ),
          if (pin != null) ...[
            const Divider(),
            ListTile(
              leading: const Icon(Icons.verified_user_rounded),
              title: const Text('Empreinte du certificat retenue'),
              subtitle: Padding(
                padding: const EdgeInsets.only(top: 4),
                child: SelectableText(fingerprintLines(pin), style: const TextStyle(fontFamily: 'monospace', fontSize: 12, color: Palette.muted)),
              ),
            ),
          ],
          if (w != null) ...[
            const Divider(),
            ListTile(leading: const Icon(Icons.key_rounded), title: Text('Session ${w.session}'), subtitle: Text(client.clientName)),
            const Divider(),
            ListTile(
              key: const Key('mfa-status'),
              leading: Icon(w.mfa ? Icons.phonelink_lock_rounded : Icons.no_encryption_rounded, color: w.mfa ? Palette.accent : Palette.warn),
              title: Text(w.mfa ? 'Double authentification activée' : 'Double authentification pas activée'),
              subtitle: Text(w.mfa
                  ? 'Un code à 6 chiffres est demandé à chaque connexion par mot de passe.'
                  : 'Ce compte est refusé depuis Internet. Active-la dans la page d\'administration web du serveur (/admin).'),
            ),
          ],
        ]),
      ),
      if (client.alertsView != null) ...[
        const SizedBox(height: 14),
        Card(
          clipBehavior: Clip.antiAlias,
          child: ListTile(
            key: const Key('alerts'),
            leading: Icon(client.alertsView!.current == null ? Icons.notifications_none_rounded : Icons.notifications_active_rounded,
                color: client.alertsView!.current == null ? Palette.muted : Palette.accent),
            title: const Text('Alertes'),
            subtitle: Text(client.alertsView!.current == null
                ? (client.alertsBlock == AlertsBlock.native ? 'Être prévenu quand l\'app est fermée' : 'Cet appareil n\'est pas prévenu quand l\'app est fermée')
                : 'Cet appareil est prévenu : ${client.alertsView!.current!.level.label.toLowerCase()}'),
            trailing: const Icon(Icons.chevron_right_rounded),
            onTap: () => Navigator.push(context, MaterialPageRoute<void>(builder: (_) => AlertsPage(client: client))),
          ),
        ),
      ],
      const SizedBox(height: 14),
      FilledButton.tonalIcon(
        key: const Key('change-credentials'),
        style: FilledButton.styleFrom(minimumSize: const Size.fromHeight(48)),
        onPressed: client.online ? () => _changeCredentials(context) : null,
        icon: const Icon(Icons.password_rounded),
        label: const Text('Changer l\'identifiant et le mot de passe'),
      ),
      const SizedBox(height: 10),
      OutlinedButton.icon(
        key: const Key('logout'),
        style: OutlinedButton.styleFrom(minimumSize: const Size.fromHeight(48), foregroundColor: Palette.crit, side: const BorderSide(color: Palette.line)),
        onPressed: () async {
          if (await confirm(context, title: 'Se déconnecter ?', message: 'La session de cet appareil est fermée sur le serveur, et il ne reçoit plus d\'alertes.', action: 'Se déconnecter')) {
            await client.logout();
          }
        },
        icon: const Icon(Icons.logout_rounded),
        label: const Text('Se déconnecter'),
      ),
    ]);
  }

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
          backgroundColor: Palette.surface,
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
