/// Un appareil venu d'une intégration Home Assistant : sa carte dans l'onglet Appareils, et sa page
/// de contrôle avec tout ce que l'intégration expose (commandes, réglages, mesures, actions, éléments
/// masqués, protections). Les confirmations sont exigées par le serveur : il renvoie la question au
/// lieu d'agir.
library;

import 'dart:async';

import 'package:material_ui/material_ui.dart';

import '../api/client.dart';
import '../api/ha.dart';
import '../api/models.dart';
import '../api/native.dart';
import 'common.dart';
import 'ha_form.dart';
import 'net_page.dart';
import 'theme.dart';

/// Appelle une méthode ; l'erreur s'affiche en bas de l'écran.
Future<bool> haSend(BuildContext context, HomeSmartClient client, String method, [List<Object?> args = const [], String? done]) async {
  try {
    await client.call(method, args, const Duration(minutes: 2));
    unawaited(client.refresh());
    if (context.mounted && done != null) {
      toast(context, done);
    }
    return true;
  } on CallError catch (e) {
    if (context.mounted) {
      toast(context, e.message);
    }
    return false;
  }
}

/// Envoie une commande ; si le serveur pose une question, la montre et recommence avec l'accord.
Future<bool> haAsk(BuildContext context, HomeSmartClient client, Future<String?> Function(bool confirmed) send) async {
  if (!client.can(Perm.control)) {
    toast(context, 'Ton compte ne peut pas commander les appareils');
    return false;
  }
  try {
    final question = await send(false);
    if (question == null) {
      return true;
    }
    if (!context.mounted || !await confirm(context, title: question, message: 'Cette protection se règle dans la page de l\'appareil.', action: 'Continuer')) {
      return false;
    }
    await send(true);
    return true;
  } on CallError catch (e) {
    if (context.mounted) {
      toast(context, e.message);
    }
    return false;
  }
}

IconData haIcon(String kind) => switch (kind) {
      'light' => Icons.lightbulb_rounded,
      'switch' || 'plug' => Icons.power_rounded,
      'cover' || 'valve' => Icons.blinds_rounded,
      'climate' || 'water_heater' => Icons.thermostat_rounded,
      'media_player' || 'remote' => Icons.speaker_rounded,
      'fan' || 'humidifier' => Icons.air_rounded,
      'lock' || 'alarm_control_panel' => Icons.lock_rounded,
      'vacuum' || 'lawn_mower' => Icons.cleaning_services_rounded,
      'camera' => Icons.videocam_rounded,
      'sensor' || 'binary_sensor' || 'weather' => Icons.sensors_rounded,
      _ => Icons.extension_rounded,
    };

class HaSection extends StatelessWidget {
  const HaSection(this.text, {super.key});
  final String text;

  @override
  Widget build(BuildContext context) => Padding(
        padding: const EdgeInsets.fromLTRB(4, 18, 4, 8),
        child: Text(text, style: const TextStyle(color: Palette.muted, fontWeight: FontWeight.w600)),
      );
}

/// Carte de l'onglet Appareils ; l'ouvrir mène à la page de contrôle.
class HaDeviceCard extends StatefulWidget {
  const HaDeviceCard({super.key, required this.client, required this.device});
  final HomeSmartClient client;
  final HaDevice device;

  @override
  State<HaDeviceCard> createState() => _HaDeviceCardState();
}

class _HaDeviceCardState extends State<HaDeviceCard> {
  bool? _pending;

  Future<void> _power(bool on) async {
    setState(() => _pending = on);
    final ok = await haAsk(context, widget.client, (c) => widget.client.haPower(widget.device.id, on, confirmed: c));
    if (ok) {
      // L'état réel arrive avec la prochaine lecture ; la valeur demandée reste affichée d'ici là.
      await Future<void>.delayed(const Duration(milliseconds: 900));
    }
    if (mounted) {
      setState(() => _pending = null);
    }
  }

  @override
  Widget build(BuildContext context) {
    final d = widget.device;
    final lit = d.online && d.lit;
    return Card(
      key: Key('ha-${d.id}'),
      clipBehavior: Clip.antiAlias,
      child: InkWell(
        onTap: () => Navigator.of(context).push(MaterialPageRoute<void>(builder: (_) => HaDevicePage(client: widget.client, id: d.id))),
        child: Padding(
          padding: const EdgeInsets.fromLTRB(14, 12, 10, 12),
          child: Row(children: [
            Container(
              width: 42,
              height: 42,
              decoration: BoxDecoration(color: lit ? Palette.accent.withValues(alpha: 0.18) : Palette.raised, borderRadius: BorderRadius.circular(12)),
              child: Icon(haIcon(d.kind), color: lit ? Palette.accent : Palette.muted),
            ),
            const SizedBox(width: 12),
            Expanded(
              child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                Text(d.name, style: const TextStyle(fontSize: 16, fontWeight: FontWeight.w600), maxLines: 1, overflow: TextOverflow.ellipsis),
                const SizedBox(height: 2),
                Text(d.online ? (d.summary.isEmpty ? d.integration : d.summary) : 'Hors ligne',
                    style: TextStyle(color: d.online ? Palette.muted : Palette.faint, fontSize: 13), maxLines: 1, overflow: TextOverflow.ellipsis),
              ]),
            ),
            if (d.canSwitch)
              Switch(key: Key('ha-switch-${d.id}'), value: _pending ?? d.lit, onChanged: d.online ? _power : null)
            else
              const Icon(Icons.chevron_right_rounded, color: Palette.faint),
          ]),
        ),
      ),
    );
  }
}

/// Page qui suit un appareil : elle se ferme s'il disparaît.
class _DeviceScaffold extends StatelessWidget {
  const _DeviceScaffold({required this.client, required this.id, required this.title, required this.builder});
  final HomeSmartClient client;
  final String id;
  final String? title;
  final List<Widget> Function(BuildContext context, HaDevice d) builder;

  @override
  Widget build(BuildContext context) => ListenableBuilder(
        listenable: client,
        builder: (context, _) {
          final d = client.haDevices.where((d) => d.id == id).firstOrNull;
          return Scaffold(
            appBar: AppBar(
              title: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                Text(title ?? d?.name ?? '', style: const TextStyle(fontWeight: FontWeight.w700), overflow: TextOverflow.ellipsis),
                if (title != null && d != null) Text(d.name, style: const TextStyle(color: Palette.muted, fontSize: 13)),
              ]),
            ),
            body: Column(children: [
              SessionBanners(client: client),
              Expanded(
                child: d == null
                    ? const Center(child: Text('Cet appareil n\'est plus là.', style: TextStyle(color: Palette.muted)))
                    : ListView(key: const Key('ha-device'), padding: const EdgeInsets.fromLTRB(18, 8, 18, 28), children: builder(context, d)),
              ),
            ]),
          );
        },
      );
}

class HaDevicePage extends StatelessWidget {
  const HaDevicePage({super.key, required this.client, required this.id});
  final HomeSmartClient client;
  final String id;

  @override
  Widget build(BuildContext context) => _DeviceScaffold(client: client, id: id, title: null, builder: _content);

  List<Widget> _content(BuildContext context, HaDevice d) {
    void open(Widget page) => unawaited(Navigator.of(context).push(MaterialPageRoute<void>(builder: (_) => page)));
    Widget nav(String label, String value, Widget Function() page) => ListTile(
          contentPadding: const EdgeInsets.symmetric(horizontal: 4),
          title: Text(label),
          trailing: Row(mainAxisSize: MainAxisSize.min, children: [
            Text(value, style: const TextStyle(color: Palette.muted)),
            const Icon(Icons.chevron_right_rounded, color: Palette.faint),
          ]),
          onTap: () => open(page()),
        );
    final native = Protocol.of(d.id);
    final e = d.mainEntity;
    final live = d.online && (e?.ok ?? false);
    final hidden = d.entities.where((e) => e.disabled).length;
    final measures = [for (final e in d.measures) if (e.cat.isEmpty && e.id != d.main) e];
    final headline = !live || e == null
        ? ''
        : e.kind == 'climate' || e.controls.isEmpty
            ? d.summary
            : e.control('on') == null && !const ['button', 'scene', 'select', 'number', 'text'].contains(e.kind)
                ? e.text
                : '';
    return [
      Text('${d.room ?? 'Sans pièce'}, par ${d.integration}', style: const TextStyle(color: Palette.muted)),
      const SizedBox(height: 14),
      HaTrouble(client: client, device: d),
      if (headline.isNotEmpty) Text(headline, style: const TextStyle(fontSize: 22, fontWeight: FontWeight.w700)),
      if (e != null) ...[
        for (final (k, v) in e.info) HaMeasure(k, v),
        const SizedBox(height: 8),
        HaControls(client: client, device: d, entity: e),
      ],
      for (final o in d.others) HaControls(client: client, device: d, entity: o, titled: true),
      for (final m in measures.take(6)) HaMeasure(m.name, m.ok ? m.text : 'indisponible'),
      const SizedBox(height: 14),
      const Divider(),
      if (d.settings.isNotEmpty) nav('Réglages de l\'appareil', '${d.settings.length}', () => _SettingsPage(client: client, id: id)),
      if (d.measures.isNotEmpty) nav('Mesures et diagnostic', '${d.measures.length}', () => _MeasuresPage(client: client, id: id)),
      if (native == null) nav('Actions avancées', '', () => _ActionsPage(client: client, id: id)),
      if (native == null && d.entities.length > 1 && client.can(Perm.settings)) nav('Éléments affichés', hidden == 0 ? '' : (hidden == 1 ? '1 masqué' : '$hidden masqués'), () => _ShownPage(client: client, id: id)),
      if (client.can(Perm.settings)) nav('Nom, pièce et protections', '', () => _PrefsPage(client: client, id: id)),
      nav(native == null ? 'Intégration' : 'Réseau', d.integration, () => native == null ? _IntegrationPage(client: client, id: id) : _NetworkPage(client: client, id: id, protocol: native)),
    ];
  }
}

class HaMeasure extends StatelessWidget {
  const HaMeasure(this.label, this.value, {super.key});
  final String label;
  final String value;

  @override
  Widget build(BuildContext context) => Padding(
        padding: const EdgeInsets.symmetric(vertical: 7),
        child: Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
          Expanded(child: Text(label, style: const TextStyle(color: Palette.muted))),
          const SizedBox(width: 12),
          Expanded(child: Text(value, textAlign: TextAlign.right)),
        ]),
      );
}

/// Ce qui empêche l'appareil de marcher.
class HaTrouble extends StatelessWidget {
  const HaTrouble({super.key, required this.client, required this.device});
  final HomeSmartClient client;
  final HaDevice device;

  @override
  Widget build(BuildContext context) {
    final e = client.ha.entry(device.entry);
    final native = Protocol.of(device.id);
    final net = client.nets.where((n) => n.protocol == native && n.state == 'failed').firstOrNull;
    final (title, text) = net != null
        ? ('Le réseau ${net.protocol.label} ne marche pas', net.error)
        : e != null && e.reauth
        ? ('À reconnecter', '${e.integration} refuse l\'accès enregistré : le mot de passe ou l\'autorisation a changé.')
        : e != null && e.problem.isNotEmpty
            ? ('L\'intégration ne marche pas', e.problem)
            : !device.online
                ? ('Hors ligne', native == null ? 'L\'appareil ne répond pas : vérifie qu\'il est branché et sur le réseau.' : 'L\'appareil ne répond pas : vérifie son alimentation ou sa pile, et qu\'il est à portée du réseau.')
                : ('', '');
    if (title.isEmpty) {
      return const SizedBox.shrink();
    }
    return Container(
      margin: const EdgeInsets.only(bottom: 14),
      padding: const EdgeInsets.all(14),
      decoration: BoxDecoration(color: Palette.warn.withValues(alpha: 0.12), borderRadius: BorderRadius.circular(14)),
      child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
        Text(title, style: const TextStyle(color: Palette.warn, fontWeight: FontWeight.w700)),
        const SizedBox(height: 4),
        Text(text, style: const TextStyle(color: Palette.muted)),
        if (e != null && e.reauth && client.can(Perm.settings))
          TextButton(
            onPressed: () => Navigator.of(context).push(MaterialPageRoute<bool>(builder: (_) => HaFormPage(client: client, what: {'kind': 'reauth', 'entry': e.id}))),
            child: const Text('Reconnecter'),
          ),
      ]),
    );
  }
}

/// Toutes les commandes d'une entité.
class HaControls extends StatefulWidget {
  const HaControls({super.key, required this.client, required this.device, required this.entity, this.titled = false});
  final HomeSmartClient client;
  final HaDevice device;
  final HaEntity entity;

  /// Entité secondaire : son nom est affiché.
  final bool titled;

  @override
  State<HaControls> createState() => _HaControlsState();
}

class _HaControlsState extends State<HaControls> {
  /// Valeurs demandées, affichées jusqu'à la réponse de l'appareil.
  final Map<String, Object?> _asked = {};
  final _code = TextEditingController();

  @override
  void dispose() {
    _code.dispose();
    super.dispose();
  }

  bool get _live => widget.device.online && widget.entity.ok;

  Future<void> _set(HaControl c, Object? value) async {
    if (!c.isButton) {
      setState(() => _asked[c.key] = value);
    }
    final ok = await haAsk(context, widget.client, (yes) => widget.client.haSet(widget.device.id, widget.entity.id, c.key, value, confirmed: yes));
    if (ok && !c.isButton) {
      await Future<void>.delayed(const Duration(milliseconds: 1200));
    }
    if (mounted) {
      setState(() => _asked.remove(c.key));
    }
  }

  @override
  Widget build(BuildContext context) {
    final e = widget.entity;
    final list = e.controls;
    final single = widget.titled && list.length == 1;
    final out = <Widget>[];
    if (widget.titled && !single) {
      out.add(HaSection(e.name));
    }
    if (list.any((c) => c.kind == 'code')) {
      out.add(Padding(
        padding: const EdgeInsets.only(bottom: 10),
        child: TextField(controller: _code, obscureText: true, autocorrect: false, enableSuggestions: false, decoration: const InputDecoration(labelText: 'Code')),
      ));
    }
    for (var i = 0; i < list.length;) {
      if (!list[i].isButton) {
        final c = single ? list[i].named(e.name) : list[i];
        out.add(Padding(padding: const EdgeInsets.only(bottom: 12), child: _control(c)));
        i++;
        continue;
      }
      // Les boutons qui se suivent partagent une ligne.
      final run = list.skip(i).takeWhile((c) => c.isButton).toList();
      i += run.length;
      out.add(Padding(
        padding: const EdgeInsets.only(bottom: 14),
        child: single
            ? Row(children: [Expanded(child: Text(e.name)), _button(run.first)])
            : Wrap(spacing: 8, runSpacing: 4, children: [for (final c in run) _button(c)]),
      ));
    }
    return Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: out);
  }

  Widget _button(HaControl c) => OutlinedButton(
        key: Key('ha-${widget.entity.id}-${c.key}'),
        style: OutlinedButton.styleFrom(foregroundColor: Palette.text, side: const BorderSide(color: Palette.line)),
        onPressed: _live
            ? () {
                final code = _code.text;
                _code.clear();
                unawaited(_set(c, c.kind == 'code' && code.isNotEmpty ? code : null));
              }
            : null,
        child: Text(c.label),
      );

  Widget _control(HaControl c) {
    final key = Key('ha-${widget.entity.id}-${c.key}');
    final value = _asked.containsKey(c.key) ? _asked[c.key] : c.value;
    final title = Padding(padding: const EdgeInsets.only(bottom: 6), child: Text(c.label));
    switch (c.kind) {
      case 'switch':
        return SwitchListTile(key: key, contentPadding: EdgeInsets.zero, title: Text(c.label), value: value == true, onChanged: _live ? (v) => _set(c, v) : null);
      case 'range':
        final (lo, hi, step) = (c.min ?? 0, c.max ?? 100, c.step ?? 1);
        if (c.style == 'box' || (hi - lo) / (step > 0 ? step : 1) > 5000) {
          return _Entry(key: key, label: c.label, hint: 'de ${shown(lo)} à ${shown(hi)}${c.unit == null ? '' : ' ${c.unit}'}', first: shown(value).replaceAll('.', ','), number: true, onSend: _live ? (t) => _number(c, t) : null);
        }
        return Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
          title,
          LevelSlider(key: key, value: value is num ? value.toDouble() : lo, min: lo, max: hi, step: step, unit: c.unit, onDone: _live ? (v) => _set(c, v) : null),
        ]);
      case 'choice':
        return Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
          title,
          HaChoice(key: key, options: c.options, value: value, onChanged: _live ? (v) => _set(c, v) : null),
        ]);
      case 'color':
        final hs = [for (final x in value is List ? value : const []) if (x is num) x.toDouble()];
        return Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
          title,
          ColourPad(key: key, value: hs.length == 2 ? (hs[0], hs[1]) : null, onDone: _live ? (h, s) => _set(c, [h, s]) : null),
        ]);
      default:
        final hint = switch (c.kind) { 'date' => '2026-12-31', 'time' => '18:30', 'datetime' => '2026-12-31 18:30', _ => null };
        return _Entry(key: key, label: c.label, hint: hint, first: c.secret ? '' : shown(value), secret: c.secret, onSend: _live ? (t) => _set(c, t) : null);
    }
  }

  void _number(HaControl c, String text) {
    final n = parseNumber(text);
    if (n == null) {
      toast(context, '« $text » n\'est pas un nombre');
      return;
    }
    unawaited(_set(c, n == n.roundToDouble() ? n.round() : n));
  }
}

/// Texte à saisir, envoyé par son bouton.
class _Entry extends StatefulWidget {
  const _Entry({super.key, required this.label, required this.first, required this.onSend, this.hint, this.secret = false, this.number = false});
  final String label;
  final String first;
  final String? hint;
  final bool secret;
  final bool number;
  final ValueChanged<String>? onSend;

  @override
  State<_Entry> createState() => _EntryState();
}

class _EntryState extends State<_Entry> {
  late final _text = TextEditingController(text: widget.first);

  @override
  void didUpdateWidget(_Entry old) {
    super.didUpdateWidget(old);
    // Changé ailleurs, et rien n'est en train d'être tapé ici.
    if (old.first != widget.first && _text.text == old.first) {
      _text.text = widget.first;
    }
  }

  @override
  void dispose() {
    _text.dispose();
    super.dispose();
  }

  void _send() {
    if (_text.text.trim().isNotEmpty) {
      widget.onSend?.call(_text.text);
    }
  }

  @override
  Widget build(BuildContext context) => TextField(
        controller: _text,
        enabled: widget.onSend != null,
        obscureText: widget.secret,
        autocorrect: false,
        keyboardType: widget.number ? const TextInputType.numberWithOptions(decimal: true, signed: true) : null,
        decoration: InputDecoration(labelText: widget.label, hintText: widget.hint, suffixIcon: IconButton(tooltip: 'Envoyer', icon: const Icon(Icons.send_rounded), onPressed: _send)),
        onSubmitted: (_) => _send(),
      );
}

class _SettingsPage extends StatelessWidget {
  const _SettingsPage({required this.client, required this.id});
  final HomeSmartClient client;
  final String id;

  @override
  Widget build(BuildContext context) => _DeviceScaffold(
        client: client,
        id: id,
        title: 'Réglages de l\'appareil',
        builder: (context, d) => [const SizedBox(height: 8), for (final e in d.settings) HaControls(key: ValueKey(e.id), client: client, device: d, entity: e, titled: true)],
      );
}

class _MeasuresPage extends StatelessWidget {
  const _MeasuresPage({required this.client, required this.id});
  final HomeSmartClient client;
  final String id;

  @override
  Widget build(BuildContext context) => _DeviceScaffold(
        client: client,
        id: id,
        title: 'Mesures et diagnostic',
        builder: (context, d) => [
          for (final (title, diag) in const [('Mesures', false), ('Diagnostic', true)])
            if (d.measures.any((e) => e.cat.isNotEmpty == diag)) ...[
              HaSection(title),
              for (final e in d.measures.where((e) => e.cat.isNotEmpty == diag)) HaMeasure(e.name, e.ok ? e.text : 'indisponible'),
            ],
          const SizedBox(height: 18),
          OutlinedButton(onPressed: d.online ? () => haSend(context, client, 'ha_refresh', [id], 'Relecture demandée') : null, child: const Text('Relire l\'appareil')),
        ],
      );
}

/// Ce que l'appareil montre dans HomeSmart ; une partie est masquée d'origine par l'intégration.
class _ShownPage extends StatelessWidget {
  const _ShownPage({required this.client, required this.id});
  final HomeSmartClient client;
  final String id;

  @override
  Widget build(BuildContext context) => _DeviceScaffold(
        client: client,
        id: id,
        title: 'Éléments affichés',
        builder: (context, d) => [
          const Text('Beaucoup d\'intégrations masquent d\'origine leurs éléments les plus techniques. Les afficher relance l\'intégration : compte quelques secondes.', style: TextStyle(color: Palette.muted, fontSize: 13)),
          for (final e in d.entities)
            SwitchListTile(
              contentPadding: EdgeInsets.zero,
              title: Text(e.name),
              subtitle: Text(
                switch (e.cat) { 'config' => 'réglage', 'diagnostic' => 'diagnostic', _ => e.controls.isEmpty ? 'mesure' : 'commande' },
                style: const TextStyle(color: Palette.faint, fontSize: 13),
              ),
              value: !e.disabled,
              onChanged: (v) => haSend(context, client, 'ha_show', [id, e.id, v]),
            ),
        ],
      );
}

/// Nom, pièce, protections et présence sur l'accueil.
class _PrefsPage extends StatefulWidget {
  const _PrefsPage({required this.client, required this.id});
  final HomeSmartClient client;
  final String id;

  @override
  State<_PrefsPage> createState() => _PrefsPageState();
}

class _PrefsPageState extends State<_PrefsPage> {
  late final HaDevice? _first = widget.client.haDevices.where((d) => d.id == widget.id).firstOrNull;
  late final _name = TextEditingController(text: _first?.name);
  late final _room = TextEditingController(text: _first?.room);

  @override
  void dispose() {
    _name.dispose();
    _room.dispose();
    super.dispose();
  }

  Future<void> _save(Map<String, Object?> prefs, [String? done]) => haSend(context, widget.client, 'ha_prefs', [widget.id, prefs], done);

  @override
  Widget build(BuildContext context) => _DeviceScaffold(
        client: widget.client,
        id: widget.id,
        title: 'Nom, pièce et protections',
        builder: (context, d) => [
          const SizedBox(height: 8),
          TextField(controller: _name, decoration: const InputDecoration(labelText: 'Nom')),
          const SizedBox(height: 12),
          TextField(controller: _room, decoration: const InputDecoration(labelText: 'Pièce')),
          const SizedBox(height: 6),
          Text('Un nom ou une pièce vide reprend ce que donne ${Protocol.of(widget.id) == null ? 'l\'intégration' : 'l\'appareil'}.', style: const TextStyle(color: Palette.faint, fontSize: 13)),
          const SizedBox(height: 10),
          FilledButton(onPressed: () => _save({'name': _name.text, 'room': _room.text}, 'Enregistré'), child: const Text('Enregistrer')),
          const HaSection('Protections'),
          SwitchListTile(
            contentPadding: EdgeInsets.zero,
            title: const Text('Demander avant d\'allumer'),
            subtitle: const Text('Chauffage, plaque, outil : le serveur refuse sans ton accord.', style: TextStyle(color: Palette.faint, fontSize: 13)),
            value: d.confirmOn,
            onChanged: (v) => _save({'confirm_on': v}),
          ),
          SwitchListTile(
            contentPadding: EdgeInsets.zero,
            title: const Text('Demander avant d\'éteindre'),
            subtitle: const Text('Prise qui alimente un PC, un congélateur, une box…', style: TextStyle(color: Palette.faint, fontSize: 13)),
            value: d.confirmOff,
            onChanged: (v) => _save({'confirm_off': v}),
          ),
          const HaSection('Accueil'),
          SwitchListTile(
            contentPadding: EdgeInsets.zero,
            title: const Text('Afficher avec les autres appareils'),
            subtitle: Text('Retiré, il reste dans « ${Protocol.of(widget.id)?.label ?? 'Intégrations Home Assistant'} ».', style: const TextStyle(color: Palette.faint, fontSize: 13)),
            value: !d.hidden,
            onChanged: (v) => _save({'hidden': !v}),
          ),
        ],
      );
}

class _IntegrationPage extends StatelessWidget {
  const _IntegrationPage({required this.client, required this.id});
  final HomeSmartClient client;
  final String id;

  @override
  Widget build(BuildContext context) => _DeviceScaffold(
        client: client,
        id: id,
        title: 'Intégration',
        builder: (context, d) {
          final e = client.ha.entry(d.entry);
          return [
            HaTrouble(client: client, device: d),
            for (final (k, v) in [('Intégration', d.integration), ('Ajoutée comme', e?.title ?? ''), ('Fabricant', d.maker), ('Modèle', d.model), ('Version', d.version)])
              if (v.isNotEmpty) HaMeasure(k, v),
            const SizedBox(height: 10),
            if (e != null) HaEntryActions(client: client, entry: e),
          ];
        },
      );
}

/// Le réseau d'un appareil natif : ce qu'il est, et son retrait.
class _NetworkPage extends StatelessWidget {
  const _NetworkPage({required this.client, required this.id, required this.protocol});
  final HomeSmartClient client;
  final String id;
  final Protocol protocol;

  @override
  Widget build(BuildContext context) => _DeviceScaffold(
        client: client,
        id: id,
        title: 'Réseau',
        builder: (context, d) => [
          for (final (k, v) in [('Réseau', d.integration), ('Fabricant', d.maker), ('Modèle', d.model), ('Version', d.version), ('Identifiant', d.id.substring(protocol.prefix.length))])
            if (v.isNotEmpty) HaMeasure(k, v),
          if (Protocol.bridgeOf(d.id) case final bridge?) HaMeasure('Relié par', client.haDevices.where((b) => b.id == bridge).firstOrNull?.name ?? 'son pont'),
          const SizedBox(height: 10),
          if (client.can(Perm.control)) TextButton(style: TextButton.styleFrom(alignment: Alignment.centerLeft), onPressed: () => haSend(context, client, 'ha_refresh', [d.id], 'État demandé'), child: const Text('Relire son état')),
          // Un appareil relié ne part qu'avec son pont, ou depuis l'application de ce pont.
          if (client.can(Perm.settings) && Protocol.bridgeOf(d.id) == null)
            TextButton(style: TextButton.styleFrom(foregroundColor: Palette.crit, alignment: Alignment.centerLeft), onPressed: () => forgetDevice(context, client, d), child: const Text('Retirer du réseau')),
        ],
      );
}

/// Réglages d'une intégration ajoutée : options, adresse, ajouts, relance, retrait.
class HaEntryActions extends StatelessWidget {
  const HaEntryActions({super.key, required this.client, required this.entry});
  final HomeSmartClient client;
  final HaEntry entry;

  @override
  Widget build(BuildContext context) {
    if (!client.can(Perm.settings)) {
      return const SizedBox.shrink();
    }
    final e = entry;
    Widget go(String label, Map<String, Object?> what) => ListTile(
          contentPadding: const EdgeInsets.symmetric(horizontal: 16),
          title: Text(label),
          trailing: const Icon(Icons.chevron_right_rounded, color: Palette.faint),
          onTap: () => Navigator.of(context).push(MaterialPageRoute<bool>(builder: (_) => HaFormPage(client: client, what: {...what, 'entry': e.id}))),
        );
    return Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
      if (e.reauth) go('Reconnecter', {'kind': 'reauth'}),
      if (e.options) go('Réglages de l\'intégration', {'kind': 'options'}),
      if (e.reconfigure) go('Changer l\'adresse ou le compte', {'kind': 'reconfigure'}),
      for (final a in e.adds) go(a.label, {'kind': 'subentry', 'type': shown(a.value)}),
      Padding(
        padding: const EdgeInsets.fromLTRB(10, 4, 10, 10),
        child: Row(children: [
          TextButton(onPressed: () => haSend(context, client, 'ha_reload_entry', [e.id], 'Intégration relancée'), child: const Text('Relancer')),
          TextButton(style: TextButton.styleFrom(foregroundColor: Palette.crit), onPressed: () => _remove(context), child: const Text('Retirer')),
        ]),
      ),
    ]);
  }

  Future<void> _remove(BuildContext context) async {
    final n = client.haDevices.where((d) => d.entry == entry.id).length;
    final ok = await confirm(
      context,
      title: 'Retirer « ${entry.title} » ?',
      message: n == 0 ? 'Son accès enregistré est effacé.' : 'Ses appareils ($n) quittent HomeSmart, avec leurs réglages et leurs programmes. Son accès enregistré est effacé.',
      action: 'Retirer',
      danger: true,
    );
    if (ok && context.mounted) {
      await haSend(context, client, 'ha_remove_entry', [entry.id], 'Intégration retirée');
    }
  }
}

/// Actions propres à l'intégration : chacune avec ses champs et sa réponse.
class _ActionsPage extends StatefulWidget {
  const _ActionsPage({required this.client, required this.id});
  final HomeSmartClient client;
  final String id;

  @override
  State<_ActionsPage> createState() => _ActionsPageState();
}

class _ActionsPageState extends State<_ActionsPage> {
  List<HaAction>? _list;
  String? _error;

  @override
  void initState() {
    super.initState();
    unawaited(_read());
  }

  Future<void> _read() async {
    try {
      final l = HaAction.list(await widget.client.call('ha_actions', [widget.id], const Duration(seconds: 60)));
      if (mounted) {
        setState(() => _list = l);
      }
    } on CallError catch (e) {
      if (mounted) {
        setState(() => _error = e.message);
      }
    }
  }

  @override
  Widget build(BuildContext context) => _DeviceScaffold(
        client: widget.client,
        id: widget.id,
        title: 'Actions avancées',
        builder: (context, d) => [
          if (_error != null)
            Text(_error!, style: const TextStyle(color: Palette.crit))
          else if (_list == null)
            const Waiting('Lecture des actions…')
          else if (_list!.isEmpty)
            Text('${d.integration} n\'a pas d\'action à elle : tout ce que l\'appareil sait faire est déjà dans sa page.', style: const TextStyle(color: Palette.muted))
          else
            for (final a in _list!)
              ExpansionTile(
                key: ValueKey(a.service),
                shape: const Border(),
                tilePadding: const EdgeInsets.symmetric(horizontal: 4),
                childrenPadding: const EdgeInsets.fromLTRB(4, 0, 4, 14),
                title: Text(a.name),
                subtitle: a.help.isEmpty ? null : Text(a.help, style: const TextStyle(color: Palette.muted, fontSize: 13)),
                children: [_ActionForm(client: widget.client, device: d, action: a)],
              ),
        ],
      );
}

class _ActionForm extends StatefulWidget {
  const _ActionForm({required this.client, required this.device, required this.action});
  final HomeSmartClient client;
  final HaDevice device;
  final HaAction action;

  @override
  State<_ActionForm> createState() => _ActionFormState();
}

class _ActionFormState extends State<_ActionForm> {
  late final Map<String, Object?> _draft = HaField.initial(widget.action.fields);
  bool _busy = false;
  String? _answer;

  Future<void> _run() async {
    final a = widget.action;
    final m = HaField.missing(a.fields, _draft);
    if (m != null) {
      toast(context, 'Il manque « ${m.label} »');
      return;
    }
    setState(() => _busy = true);
    String? answer;
    final ok = await haAsk(context, widget.client, (yes) async {
      final r = await widget.client.call('ha_run', [widget.device.id, a.service, _draft, yes], const Duration(minutes: 2));
      final j = r is Map ? r : const <String, Object?>{};
      answer = j['answer'] is String ? j['answer'] as String : null;
      return j['ask'] is String ? j['ask'] as String : null;
    });
    if (mounted) {
      setState(() {
        _busy = false;
        _answer = ok ? (answer ?? 'C\'est lancé.') : null;
      });
    }
  }

  @override
  Widget build(BuildContext context) => Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
        if (!widget.action.target)
          Padding(
            padding: const EdgeInsets.only(bottom: 10),
            child: Text('Cette action concerne toute l\'intégration ${widget.device.integration}, pas seulement cet appareil.', style: const TextStyle(color: Palette.faint, fontSize: 13)),
          ),
        HaFields(fields: widget.action.fields, draft: _draft),
        FilledButton(onPressed: _busy ? null : _run, child: const Text('Lancer')),
        if (_answer != null) Padding(padding: const EdgeInsets.only(top: 10), child: SelectableText(_answer!, style: const TextStyle(color: Palette.muted))),
      ]);
}
