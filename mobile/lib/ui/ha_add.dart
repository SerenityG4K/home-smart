/// Intégrations Home Assistant : installation du module sur le serveur, appareils trouvés sur le
/// réseau, recherche dans le catalogue, intégrations ajoutées.
library;

import 'dart:async';

import 'package:material_ui/material_ui.dart';

import '../api/client.dart';
import '../api/ha.dart';
import '../api/models.dart';
import 'common.dart';
import 'ha_form.dart';
import 'ha_page.dart';
import 'theme.dart';

/// Carte de l'onglet Appareils ; ouvre la page des intégrations.
class HaAddCard extends StatelessWidget {
  const HaAddCard({super.key, required this.client});
  final HomeSmartClient client;

  @override
  Widget build(BuildContext context) {
    final ha = client.ha;
    final text = switch (ha.state) {
      'installing' => ha.step ?? 'Installation…',
      'starting' => 'Démarrage…',
      'failed' => 'Le module ne marche pas',
      'ready' when ha.found.isNotEmpty => ha.found.length == 1 ? '1 appareil trouvé sur ton réseau' : '${ha.found.length} appareils trouvés sur ton réseau',
      _ => 'Ajouter un appareil d\'une autre marque',
    };
    return Card(
      child: ListTile(
        key: const Key('ha-card'),
        leading: const Icon(Icons.extension_rounded, color: Palette.accent),
        title: const Text('Intégrations Home Assistant', style: TextStyle(fontWeight: FontWeight.w700)),
        subtitle: Text(text, style: TextStyle(color: ha.state == 'failed' ? Palette.warn : Palette.muted)),
        trailing: const Icon(Icons.chevron_right_rounded, color: Palette.faint),
        onTap: () => Navigator.of(context).push(MaterialPageRoute<void>(builder: (_) => HaAddPage(client: client))),
      ),
    );
  }
}

class HaAddPage extends StatefulWidget {
  const HaAddPage({super.key, required this.client});
  final HomeSmartClient client;

  @override
  State<HaAddPage> createState() => _HaAddPageState();
}

class _HaAddPageState extends State<HaAddPage> {
  List<HaIntegration>? _catalog;
  bool _asked = false;
  String _query = '';
  String? _error;

  HomeSmartClient get client => widget.client;

  Future<void> _read() async {
    _asked = true;
    try {
      final list = HaIntegration.list(await client.call('ha_catalog', const [], const Duration(seconds: 60)));
      if (mounted) {
        setState(() => _catalog = list);
      }
    } on CallError catch (e) {
      if (mounted) {
        setState(() => _error = e.message);
      }
    }
  }

  void _open(Map<String, Object?> what) => unawaited(Navigator.of(context).push(MaterialPageRoute<bool>(builder: (_) => HaFormPage(client: client, what: what))));

  @override
  Widget build(BuildContext context) => ListenableBuilder(
        listenable: client,
        builder: (context, _) {
          if (client.ha.state == 'ready' && !_asked) {
            unawaited(_read());
          }
          return Scaffold(
            appBar: AppBar(title: const Text('Intégrations', style: TextStyle(fontWeight: FontWeight.w700))),
            body: Column(children: [
              SessionBanners(client: client),
              Expanded(child: _content()),
            ]),
          );
        },
      );

  Widget _content() {
    final ha = client.ha;
    final may = client.can(Perm.settings);
    switch (ha.state) {
      case 'installing' || 'starting':
        return Waiting(ha.state == 'starting' ? 'Démarrage des intégrations…' : '${ha.step ?? 'Installation…'}\nTu peux quitter cette page : le serveur continue tout seul.');
      case 'failed':
        return ListView(padding: const EdgeInsets.all(18), children: [
          const Text('Le module ne marche pas', style: TextStyle(fontSize: 20, fontWeight: FontWeight.w700)),
          const SizedBox(height: 8),
          Text(ha.error ?? 'Raison inconnue.', style: const TextStyle(color: Palette.muted)),
          const SizedBox(height: 18),
          FilledButton(onPressed: may ? () => haSend(context, client, 'ha_restart') : null, child: const Text('Réessayer')),
          const SizedBox(height: 8),
          TextButton(onPressed: may ? _removeModule : null, child: const Text('Retirer le module')),
        ]);
      case 'ready':
        return _ready(may);
      default:
        return ListView(padding: const EdgeInsets.all(18), children: [
          const Text('Ajoute plus de mille marques et services', style: TextStyle(fontSize: 20, fontWeight: FontWeight.w700)),
          const SizedBox(height: 8),
          const Text(
            'Ce module fait marcher dans HomeSmart les intégrations écrites pour Home Assistant, de Hue à Sonos. Home Assistant lui-même n\'est pas installé.\n\n'
            'Le serveur le télécharge une seule fois. Il prend environ 700 Mo de disque et 200 Mo de mémoire. Tes accès sont chiffrés sur le serveur, et chaque action est inscrite au journal.',
            style: TextStyle(color: Palette.muted, height: 1.4),
          ),
          const SizedBox(height: 20),
          FilledButton(key: const Key('ha-install'), onPressed: may ? () => haSend(context, client, 'ha_install') : null, child: const Text('Installer le module')),
        ]);
    }
  }

  Widget _ready(bool may) {
    final ha = client.ha;
    final hits = _query.trim().isEmpty ? const <HaIntegration>[] : search(_catalog ?? const [], _query);
    return ListView(
      key: const Key('ha-list'),
      padding: const EdgeInsets.fromLTRB(14, 8, 14, 28),
      children: [
        TextField(
          key: const Key('ha-search'),
          autocorrect: false,
          decoration: InputDecoration(
            prefixIcon: const Icon(Icons.search_rounded, color: Palette.muted),
            hintText: _catalog == null ? 'Lecture du catalogue…' : 'Chercher parmi ${_catalog!.length} intégrations',
          ),
          onChanged: (v) => setState(() => _query = v),
        ),
        if (_error != null) Padding(padding: const EdgeInsets.only(top: 8), child: Text(_error!, style: const TextStyle(color: Palette.crit))),
        const SizedBox(height: 8),
        if (_query.trim().isNotEmpty) ...[
          if (_catalog != null && hits.isEmpty) Padding(padding: const EdgeInsets.all(8), child: Text('Rien pour « ${_query.trim()} ». Essaie le nom de la marque.', style: const TextStyle(color: Palette.muted))),
          for (final i in hits.take(30))
            ListTile(
              key: Key('ha-pick-${i.domain}'),
              title: Text(i.name),
              subtitle: i.note.isEmpty ? null : Text(i.note, style: const TextStyle(color: Palette.muted, fontSize: 13)),
              trailing: i.browser ? null : const Icon(Icons.add_rounded, color: Palette.accent),
              enabled: may && !i.browser,
              onTap: () => _open({'kind': 'add', 'domain': i.domain}),
            ),
        ] else ...[
          const HaSection('Trouvés sur ton réseau'),
          if (ha.found.isEmpty) const Padding(padding: EdgeInsets.symmetric(horizontal: 4), child: Text('Rien pour l\'instant : les appareils s\'annoncent en quelques minutes.', style: TextStyle(color: Palette.faint, fontSize: 13))),
          for (final f in ha.found)
            ListTile(
              title: Text(f.name),
              subtitle: Text(f.host.isEmpty ? f.integration : '${f.integration}, à l\'adresse ${f.host}', style: const TextStyle(color: Palette.muted, fontSize: 13)),
              trailing: const Icon(Icons.add_rounded, color: Palette.accent),
              enabled: may,
              onTap: () => _open({'kind': 'found', 'key': f.key}),
            ),
          if (ha.entries.isNotEmpty) const HaSection('Ajoutées'),
          for (final e in ha.entries) _entry(e, may),
          const SizedBox(height: 18),
          Row(children: [
            Expanded(child: Text('Home Assistant ${ha.version ?? ''}', style: const TextStyle(color: Palette.faint, fontSize: 13))),
            TextButton(onPressed: may ? _removeModule : null, child: const Text('Retirer le module')),
          ]),
        ],
      ],
    );
  }

  Widget _entry(HaEntry e, bool may) {
    final mine = [for (final d in client.haDevices) if (d.entry == e.id) d];
    final trouble = e.reauth ? 'Demande à être reconnectée' : e.problem;
    return Card(
      margin: const EdgeInsets.only(bottom: 10),
      child: ExpansionTile(
        shape: const Border(),
        title: Text(e.title == e.integration ? e.title : '${e.title} (${e.integration})'),
        subtitle: Text(
          trouble.isNotEmpty ? trouble : (mine.length == 1 ? '1 appareil' : '${mine.length} appareils'),
          style: TextStyle(color: trouble.isNotEmpty ? Palette.warn : Palette.muted, fontSize: 13),
        ),
        children: [
          for (final d in mine)
            ListTile(
              title: Text(d.name),
              subtitle: d.hidden ? const Text('Retiré de l\'accueil', style: TextStyle(color: Palette.faint, fontSize: 13)) : null,
              trailing: const Icon(Icons.chevron_right_rounded, color: Palette.faint),
              onTap: () => Navigator.of(context).push(MaterialPageRoute<void>(builder: (_) => HaDevicePage(client: client, id: d.id))),
            ),
          HaEntryActions(client: client, entry: e),
        ],
      ),
    );
  }

  Future<void> _removeModule() async {
    final n = client.haDevices.length;
    final ok = await confirm(
      context,
      title: 'Retirer le module ?',
      message: 'Toutes les intégrations partent, avec leurs mots de passe${n == 0 ? '' : ', leurs $n appareils'} et les programmes qui les concernent. Rien ne permet de revenir en arrière.',
      action: 'Retirer',
      danger: true,
    );
    if (ok && mounted) {
      await haSend(context, client, 'ha_remove_module');
    }
  }
}
