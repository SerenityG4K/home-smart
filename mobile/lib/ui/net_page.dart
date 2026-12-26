/// Réseaux de la maison (Zigbee…) : choix de la clé branchée au serveur, ajout d'appareils avec leur
/// avancement, appareils du réseau, retrait. Leurs appareils ont la page de `ha_page.dart`.
library;

import 'dart:async';

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../api/client.dart';
import '../api/ha.dart';
import '../api/models.dart';
import '../api/native.dart';
import 'common.dart';
import 'ha_page.dart';
import 'theme.dart';

/// Durée d'un ajout. Un appareil dont on a le code est déjà sur le réseau : il répond vite, ou pas du tout.
int pairSecs(Protocol p) => p.needsCode ? 90 : 180;

/// Comment mettre un appareil en mode ajout.
String howToPair(Protocol p) => switch (p) {
      Protocol.zigbee =>
        'Mets l\'appareil en mode ajout : souvent un appui de 5 à 10 secondes sur son bouton, jusqu\'à ce que son voyant clignote. S\'il a déjà servi ailleurs, réinitialise-le d\'abord. Commence à un ou deux mètres de la clé.',
      Protocol.zwave => 'Appuie une fois sur le bouton de l\'appareil, ou trois fois vite : sa notice le précise. Commence à un ou deux mètres de la clé.',
      Protocol.matter =>
        'Le code se demande à l\'application où l\'appareil marche déjà : Apple Maison, Google Home, Alexa, SmartThings ou celle de sa marque. Dans ses réglages, cherche « Mode jumelage », « Associer à une autre app » ou « Partager ». Un appareil jamais installé s\'ajoute d\'abord là : c\'est elle qui le met sur ton Wi-Fi.',
      Protocol.mqtt =>
        'Dans les réglages de l\'appareil (Tasmota, ESPHome, Zigbee2MQTT…), indique ce serveur MQTT et active la découverte Home Assistant. Il apparaît dès qu\'il s\'annonce.',
    };

/// Logiciels qui pourraient tenir la clé.
String _rivals(Protocol p) => switch (p) {
      Protocol.zwave =>
        'Un réseau déjà présent sur la clé est repris. Ses appareils chiffrés par un autre logiciel (serrures, détecteurs récents) seront à retirer, puis à ajouter de nouveau. Une clé ne sert qu\'à un logiciel à la fois : ferme Z-Wave JS ou Home Assistant s\'ils l\'utilisent.',
      _ =>
        'Un réseau déjà présent sur la clé est repris tel quel, avec ses appareils. Une clé ne sert qu\'à un logiciel à la fois : ferme Zigbee2MQTT ou Home Assistant s\'ils l\'utilisent.',
    };

/// Demande confirmation, puis retire l'appareil ; s'il ne répond pas, propose de l'oublier.
Future<void> forgetDevice(BuildContext context, HomeSmartClient client, HaDevice d) async {
  final byHand = Protocol.of(d.id)?.leavesByHand ?? false;
  final mqtt = Protocol.of(d.id) == Protocol.mqtt;
  final matter = Protocol.of(d.id) == Protocol.matter;
  final go = await confirm(context,
      title: 'Retirer « ${d.name} » ?',
      message: mqtt
          ? 'Il quitte HomeSmart, avec ses réglages et ses programmes. S\'il s\'annonce toujours, il reviendra à la prochaine recherche d\'appareils.'
          : matter
          ? 'Il quitte HomeSmart, avec ses réglages et ses programmes ; ceux d\'un pont partent avec lui. Il continue de marcher avec ses autres applications. Pour le remettre, il faudra un nouveau code de partage.'
          : byHand
          ? 'Confirme, puis appuie une fois sur le bouton de l\'appareil, ou trois fois vite, dans les 40 secondes. Il quitte le réseau, avec ses réglages et ses programmes.'
          : 'Il quitte le réseau, avec ses réglages et ses programmes. Pour le remettre, il faudra l\'ajouter de nouveau.',
      action: 'Retirer', danger: true);
  if (!go || !context.mounted || await haSend(context, client, 'native_forget', [d.id, false], 'Appareil retiré du réseau') || !context.mounted) {
    return;
  }
  final force = await confirm(context,
      title: 'Oublier « ${d.name} » quand même ?',
      message: byHand
          ? 'Personne n\'a appuyé sur son bouton. S\'il est cassé ou perdu, HomeSmart peut l\'oublier sans lui.'
          : matter
          ? 'Il n\'a pas répondu. HomeSmart peut l\'oublier sans lui ; il gardera seulement une place prise pour HomeSmart jusqu\'à sa réinitialisation.'
          : 'Il n\'a pas répondu : il se croira encore sur le réseau, et pourra réapparaître tant qu\'il n\'est pas réinitialisé.',
      action: 'Oublier',
      danger: true);
  if (force && context.mounted) {
    await haSend(context, client, 'native_forget', [d.id, true], 'Appareil oublié');
  }
}

/// Carte de l'onglet Appareils : un réseau par ligne.
class NetCard extends StatelessWidget {
  const NetCard({super.key, required this.client});
  final HomeSmartClient client;

  @override
  Widget build(BuildContext context) => Card(
        child: Column(children: [
          for (final n in client.nets)
            if (n.state != 'absent' || client.can(Perm.settings))
              ListTile(
                key: Key('net-${n.protocol.name}'),
                leading: Icon(Icons.hub_rounded, color: n.state == 'absent' ? Palette.faint : Palette.accent),
                title: Text(n.protocol.label, style: const TextStyle(fontWeight: FontWeight.w700)),
                subtitle: Text(
                  switch (n.state) {
                    'absent' => switch (n.protocol) {
                        Protocol.mqtt => 'Tasmota, ESPHome, Zigbee2MQTT…',
                        Protocol.matter => 'Partagés avec Apple Maison, Google Home…',
                        _ => 'Ajouter ce réseau',
                      },
                    'failed' => 'Le réseau ne marche pas',
                    'ready' => n.devices < 2 ? '${n.devices} appareil' : '${n.devices} appareils',
                    _ => 'Ouverture du réseau…',
                  },
                  style: TextStyle(color: n.state == 'failed' ? Palette.warn : Palette.muted),
                ),
                trailing: const Icon(Icons.chevron_right_rounded, color: Palette.faint),
                onTap: () => Navigator.of(context).push(MaterialPageRoute<void>(builder: (_) => NetPage(client: client, protocol: n.protocol))),
              ),
        ]),
      );
}

class NetPage extends StatefulWidget {
  const NetPage({super.key, required this.client, required this.protocol});
  final HomeSmartClient client;
  final Protocol protocol;

  @override
  State<NetPage> createState() => _NetPageState();
}

class _NetPageState extends State<NetPage> {
  List<NetPort>? _ports;
  String? _portsError;
  bool _asked = false;

  /// Choix d'une autre clé pour un réseau déjà activé.
  bool _moving = false;
  bool _busy = false;
  final _port = TextEditingController();
  final _answer = TextEditingController();

  /// Code de partage Matter ; `_sent` : celui de l'ajout en cours.
  final _code = TextEditingController();
  bool _sent = false;

  /// Serveur MQTT de la maison.
  final _user = TextEditingController();
  final _secret = TextEditingController();

  /// Mot de passe du serveur MQTT de HomeSmart, une fois demandé.
  String? _password;

  HomeSmartClient get client => widget.client;
  Protocol get p => widget.protocol;

  @override
  void dispose() {
    _port.dispose();
    _answer.dispose();
    _code.dispose();
    _user.dispose();
    _secret.dispose();
    super.dispose();
  }

  Future<void> _readPorts() async {
    _asked = true;
    try {
      final list = NetPort.list(await client.call('native_ports', const [], const Duration(seconds: 30)));
      if (mounted) {
        setState(() {
          _ports = list;
          _portsError = null;
        });
      }
    } on CallError catch (e) {
      if (mounted) {
        setState(() {
          _ports = const [];
          _portsError = e.message;
        });
      }
    }
  }

  Future<bool> _send(String method, List<Object?> args, [String? done]) async {
    setState(() => _busy = true);
    final ok = await haSend(context, client, method, [p.name, ...args], done);
    if (mounted) {
      setState(() => _busy = false);
    }
    return ok;
  }

  Future<void> _use(String port, {String user = '', String secret = ''}) async {
    if (await _send('native_start', [{'port': port, if (user.isNotEmpty) 'user': user, if (secret.isNotEmpty) 'secret': secret}]) && mounted) {
      setState(() {
        _moving = false;
        _password = null;
        _secret.clear();
      });
    }
  }

  Future<void> _showPassword() async {
    try {
      final a = await client.call('native_access', [p.name]);
      if (mounted) {
        setState(() => _password = a is Map && a['password'] is String ? a['password'] as String : null);
      }
    } on CallError catch (e) {
      if (mounted) {
        toast(context, e.message);
      }
    }
  }

  @override
  Widget build(BuildContext context) => ListenableBuilder(
        listenable: client,
        builder: (context, _) {
          final v = client.nets.where((n) => n.protocol == p).firstOrNull ?? NetView(protocol: p);
          final may = client.can(Perm.settings);
          final choosing = may && (_moving || v.state == 'absent' || v.state == 'failed');
          if (choosing && p.needsStick && !_asked) {
            unawaited(_readPorts());
          }
          return Scaffold(
            appBar: AppBar(title: Text(p.label, style: const TextStyle(fontWeight: FontWeight.w700))),
            body: Column(children: [
              SessionBanners(client: client),
              Expanded(
                child: ListView(
                  key: const Key('net-list'),
                  padding: const EdgeInsets.fromLTRB(18, 8, 18, 28),
                  children: [
                    if (!_moving && v.state == 'ready')
                      ..._ready(v, may)
                    else if (!_moving && v.state == 'starting')
                      const Padding(padding: EdgeInsets.only(top: 60), child: Waiting('Ouverture du réseau…'))
                    else ...[
                      if (!_moving && v.state == 'failed') ...[
                        const Text('Le réseau ne marche pas', style: TextStyle(fontSize: 20, fontWeight: FontWeight.w700)),
                        const SizedBox(height: 8),
                        Text(v.error.isEmpty ? 'Raison inconnue.' : v.error, style: const TextStyle(color: Palette.muted)),
                        const SizedBox(height: 4),
                        const Text('HomeSmart réessaie tout seul. Rien n\'est perdu : tes appareils sont gardés.', style: TextStyle(color: Palette.faint, fontSize: 13)),
                        const SizedBox(height: 14),
                      ],
                      if (choosing)
                        ...switch (p) {
                          Protocol.mqtt => _chooseMqtt(v),
                          Protocol.matter => _chooseMatter(v),
                          _ => _choose(v),
                        },
                      if (may && !_moving && v.state == 'failed') _removeButton(v),
                    ],
                  ],
                ),
              ),
            ]),
          );
        },
      );

  /// Choix de la clé, ou de l'adresse d'un pont.
  List<Widget> _choose(NetView v) => [
        if (v.state == 'absent') ...[
          Text(
            'HomeSmart parle directement à tes appareils ${p.label}, sans la passerelle ni l\'application de leur marque. Il faut une clé ${p.label} branchée au serveur, ou un pont ${p.label} relié au réseau.',
            style: const TextStyle(color: Palette.muted, height: 1.4),
          ),
        ],
        Row(children: [
          const Expanded(child: HaSection('Clés branchées au serveur')),
          TextButton(
            onPressed: _ports == null
                ? null
                : () => setState(() {
                      _ports = null;
                      _asked = false;
                    }),
            child: const Text('Chercher'),
          ),
        ]),
        if (_ports == null) const LinearProgressIndicator(),
        if (_portsError != null) Text(_portsError!, style: const TextStyle(color: Palette.crit)),
        if (_portsError == null && (_ports?.isEmpty ?? false))
          const Text('Aucune pour l\'instant. Branche la clé, puis cherche à nouveau.', style: TextStyle(color: Palette.faint, fontSize: 13)),
        for (final port in _ports ?? const <NetPort>[])
          ListTile(
            contentPadding: const EdgeInsets.symmetric(horizontal: 4),
            title: Text(port.name.isEmpty ? port.path : port.name),
            subtitle: Text(
              switch (port.guess) {
                null => port.name.isEmpty ? '' : port.path,
                final g when g == p => 'Clé ${p.label}, sur ${port.path}',
                final g => 'Sans doute une clé ${g.label}, sur ${port.path}',
              },
              style: const TextStyle(color: Palette.muted, fontSize: 13),
            ),
            trailing: TextButton(onPressed: _busy ? null : () => _use(port.path), child: const Text('Utiliser')),
          ),
        const HaSection('Ou un pont réseau'),
        Row(children: [
          Expanded(child: TextField(controller: _port, autocorrect: false, keyboardType: TextInputType.url, decoration: const InputDecoration(hintText: 'tcp://192.168.1.20:6638'))),
          const SizedBox(width: 10),
          FilledButton(onPressed: _busy ? null : () => _use(_port.text.trim()), child: const Text('Utiliser')),
        ]),
        const SizedBox(height: 12),
        Text(_rivals(p), style: const TextStyle(color: Palette.faint, fontSize: 13, height: 1.4)),
        if (_moving) Align(alignment: Alignment.centerLeft, child: TextButton(onPressed: () => setState(() => _moving = false), child: const Text('Garder la clé actuelle'))),
      ];

  /// Matter : rien à choisir, il suffit de l'activer.
  List<Widget> _chooseMatter(NetView v) => [
        if (v.state == 'absent') ...[
          const Text(
            'HomeSmart commande directement tes appareils Matter, par le réseau local et sans cloud. Ils restent aussi dans Apple Maison, Google Home ou Alexa : un appareil Matter peut servir plusieurs applications à la fois.',
            style: TextStyle(color: Palette.muted, height: 1.4),
          ),
          const SizedBox(height: 14),
        ],
        FilledButton(key: const Key('matter-start'), onPressed: _busy ? null : () => _use(''), child: Text(v.state == 'absent' ? 'Activer Matter' : 'Réessayer')),
        if (v.state == 'absent') ...[
          const SizedBox(height: 10),
          const Text(
            'La première fois, HomeSmart télécharge le registre public des fabricants Matter, pour reconnaître les vrais appareils des copies.',
            style: TextStyle(color: Palette.faint, fontSize: 13, height: 1.4),
          ),
        ],
      ];

  /// Ajout avec un code : le champ, puis où trouver ce code.
  Widget _codeField() {
    Future<void> add() async {
      final code = _code.text.trim();
      if (code.isNotEmpty && !_busy) {
        _sent = true;
        await _send('native_pair', [pairSecs(p), code]);
      }
    }

    return Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
      const HaSection('Ajouter un appareil'),
      Row(children: [
        Expanded(
          child: TextField(
            key: const Key('net-code'),
            controller: _code,
            autocorrect: false,
            enableSuggestions: false,
            onChanged: (_) => setState(() {}),
            onSubmitted: (_) => add(),
            decoration: const InputDecoration(labelText: 'Code de partage', hintText: '1234-567-8901'),
          ),
        ),
        const SizedBox(width: 10),
        FilledButton(key: const Key('net-pair'), onPressed: _busy || _code.text.trim().isEmpty ? null : add, child: const Text('Ajouter')),
      ]),
      const SizedBox(height: 10),
      Text(howToPair(p), style: const TextStyle(color: Palette.faint, fontSize: 13, height: 1.4)),
    ]);
  }

  /// MQTT : le serveur de HomeSmart, ou celui de la maison.
  List<Widget> _chooseMqtt(NetView v) {
    if (!_asked) {
      // Ce qui est déjà réglé se retouche, sans tout retaper.
      _asked = true;
      _port.text = v.port;
      _user.text = v.user;
    }
    const faint = TextStyle(color: Palette.faint, fontSize: 13, height: 1.4);
    return [
      if (v.state == 'absent')
        const Text(
          'Tasmota, ESPHome, Zigbee2MQTT et bien d\'autres se parlent par un serveur MQTT. HomeSmart y trouve leurs appareils et les commande, sans compte ni Internet.',
          style: TextStyle(color: Palette.muted, height: 1.4),
        ),
      const HaSection('Serveur de HomeSmart'),
      const Text('Rien à installer : tu donnes ensuite son adresse et son mot de passe à tes appareils.', style: faint),
      const SizedBox(height: 10),
      FilledButton(
        key: const Key('mqtt-own'),
        onPressed: _busy ? null : () => _use(''),
        child: Text(v.state != 'absent' && v.port.isEmpty ? 'Relancer' : 'Utiliser ce serveur'),
      ),
      const SizedBox(height: 12),
      const HaSection('Ou un serveur MQTT déjà chez toi'),
      const Text('Mosquitto, ou celui d\'un Zigbee2MQTT ou d\'un Home Assistant déjà en place : ses appareils arrivent d\'eux-mêmes.', style: faint),
      const SizedBox(height: 10),
      TextField(
        key: const Key('mqtt-address'),
        controller: _port,
        autocorrect: false,
        keyboardType: TextInputType.url,
        onChanged: (_) => setState(() {}),
        decoration: const InputDecoration(labelText: 'Adresse', hintText: '192.168.1.20'),
      ),
      const SizedBox(height: 10),
      TextField(controller: _user, autocorrect: false, decoration: const InputDecoration(labelText: 'Utilisateur (facultatif)')),
      const SizedBox(height: 10),
      TextField(
        controller: _secret,
        autocorrect: false,
        enableSuggestions: false,
        obscureText: true,
        decoration: InputDecoration(labelText: v.user.isEmpty ? 'Mot de passe (facultatif)' : 'Mot de passe (vide : inchangé)'),
      ),
      const SizedBox(height: 12),
      OutlinedButton(
        onPressed: _busy || _port.text.trim().isEmpty ? null : () => _use(_port.text.trim(), user: _user.text.trim(), secret: _secret.text),
        child: const Text('Se connecter'),
      ),
      if (_moving) Align(alignment: Alignment.centerLeft, child: TextButton(onPressed: () => setState(() => _moving = false), child: const Text('Garder le serveur actuel'))),
    ];
  }

  /// Le mot de passe du serveur MQTT de HomeSmart, montré à la demande.
  Widget _access() => Row(children: [
        const Expanded(child: Text('Mot de passe', style: TextStyle(color: Palette.muted))),
        if (_password case final word?) ...[
          SelectableText(word, style: const TextStyle(fontFamily: 'monospace', fontSize: 13)),
          IconButton(
            tooltip: 'Copier',
            icon: const Icon(Icons.copy_rounded, size: 18),
            onPressed: () {
              unawaited(Clipboard.setData(ClipboardData(text: word)));
              toast(context, 'Mot de passe copié');
            },
          ),
        ] else
          TextButton(key: const Key('mqtt-password'), onPressed: _showPassword, child: const Text('Afficher')),
      ]);

  void _open(String id) => unawaited(Navigator.of(context).push(MaterialPageRoute<void>(builder: (_) => HaDevicePage(client: client, id: id))));

  List<Widget> _ready(NetView v, bool may) {
    final pairing = v.pairing;
    if (_sent && pairing.found.any((f) => f.done)) {
      _sent = false;
      _code.clear();
    }
    // Celui qui arrive est déjà montré plus haut.
    bool coming(String id) => pairing.found.any((f) => f.device == id && !f.done);
    final mine = [for (final d in client.haDevices) if (Protocol.of(d.id) == p && !coming(d.id)) d];
    return [
      if (may)
        if (pairing.left > 0 || pairing.question.isNotEmpty)
          _pairing(pairing)
        else if (p.needsCode)
          _codeField()
        else
          FilledButton.icon(
            key: const Key('net-pair'),
            onPressed: _busy ? null : () => _send('native_pair', [pairSecs(p), '']),
            icon: const Icon(Icons.add_rounded),
            label: const Text('Ajouter un appareil'),
          ),
      if (may && p.leavesByHand && pairing.left == 0 && pairing.question.isEmpty)
        TextButton(key: const Key('net-free'), onPressed: _busy ? null : () => _send('native_free', [60]), child: const Text('Libérer un appareil qui a servi ailleurs')),
      for (final f in pairing.found)
        ListTile(
          contentPadding: const EdgeInsets.symmetric(horizontal: 4),
          leading: f.done
              ? const Icon(Icons.check_circle_rounded, color: Palette.accent)
              : f.failed
                  ? const Icon(Icons.warning_rounded, color: Palette.warn)
                  : const SizedBox(width: 22, height: 22, child: CircularProgressIndicator(strokeWidth: 2.5)),
          title: Text(client.haDevices.where((d) => d.id == f.device).firstOrNull?.name ?? f.name),
          subtitle: Text(f.step, style: TextStyle(color: f.failed ? Palette.warn : Palette.muted, fontSize: 13)),
          trailing: f.done && f.device.isNotEmpty ? const Icon(Icons.chevron_right_rounded, color: Palette.faint) : null,
          onTap: f.done && f.device.isNotEmpty ? () => _open(f.device) : null,
        ),
      const HaSection('Appareils'),
      if (mine.isEmpty)
        Text(
          switch (p) {
            Protocol.mqtt => 'Aucun pour l\'instant. Un appareil apparaît dès qu\'il s\'annonce sur ce serveur.',
            Protocol.matter => 'Aucun pour l\'instant.',
            _ => 'Aucun pour l\'instant. Un appareil déjà sur ce réseau apparaît dès qu\'il parle.',
          },
          style: const TextStyle(color: Palette.faint, fontSize: 13),
        ),
      if (mine.isEmpty && v.region.isNotEmpty)
        Padding(
          padding: const EdgeInsets.only(top: 6),
          child: Text(
            'La clé est réglée sur la région radio « ${v.region} ». Un appareil n\'entend que celle du pays où il est vendu : change-la plus bas si ce n\'est pas la tienne.',
            style: const TextStyle(color: Palette.faint, fontSize: 13),
          ),
        ),
      for (final d in mine)
        ListTile(
          key: Key('net-device-${d.id}'),
          contentPadding: const EdgeInsets.symmetric(horizontal: 4),
          leading: Icon(haIcon(d.kind), color: d.online ? Palette.muted : Palette.faint),
          title: Text(d.name),
          subtitle: Text(
            [d.online ? d.summary : 'Hors ligne', if (d.hidden) 'retiré de l\'accueil' else if (d.room != null) d.room!].join(', '),
            style: const TextStyle(color: Palette.muted, fontSize: 13),
          ),
          trailing: const Icon(Icons.chevron_right_rounded, color: Palette.faint),
          onTap: () => _open(d.id),
        ),
      HaSection(p == Protocol.mqtt ? 'Serveur MQTT' : 'Réseau'),
      for (final (k, t) in v.info) HaMeasure(k, t),
      if (may && p == Protocol.mqtt && v.port.isEmpty) _access(),
      if (may) ...[
        const SizedBox(height: 10),
        if (p == Protocol.mqtt)
          TextButton(
            style: TextButton.styleFrom(alignment: Alignment.centerLeft),
            onPressed: () => setState(() {
              _moving = true;
              _asked = false;
            }),
            child: const Text('Changer de serveur'),
          ),
        if (p.needsStick) ...[
          TextButton(
            style: TextButton.styleFrom(alignment: Alignment.centerLeft),
            onPressed: () => setState(() {
              _moving = true;
              _asked = false;
              _ports = null;
            }),
            child: const Text('Changer de clé'),
          ),
          if (v.regions.isNotEmpty)
            TextButton(
              key: const Key('net-region'),
              style: TextButton.styleFrom(alignment: Alignment.centerLeft),
              onPressed: _busy ? null : () => _region(v),
              child: const Text('Changer de région radio'),
            ),
          TextButton(style: TextButton.styleFrom(foregroundColor: Palette.crit, alignment: Alignment.centerLeft), onPressed: _busy ? null : _reset, child: const Text('Repartir d\'un réseau neuf')),
        ],
        _removeButton(v),
      ],
    ];
  }

  Widget _pairing(NetPairing x) => Container(
        padding: const EdgeInsets.all(14),
        decoration: BoxDecoration(color: Palette.accent.withValues(alpha: 0.12), borderRadius: BorderRadius.circular(14)),
        child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
          Row(children: [
            const SizedBox(width: 20, height: 20, child: CircularProgressIndicator(strokeWidth: 2.5)),
            const SizedBox(width: 12),
            Expanded(
              child: Text(
                x.left == 0
                    ? 'Un appareil arrive'
                    : p.needsCode
                        ? 'Ajout en cours'
                        : p == Protocol.mqtt
                            ? 'Recherche encore ${duration(x.left)}'
                            : '${x.removing ? 'Retrait' : 'Ajout'} ouvert encore ${duration(x.left)}',
                style: const TextStyle(fontWeight: FontWeight.w700),
              ),
            ),
            TextButton(key: const Key('net-stop'), onPressed: _busy ? null : () => _send('native_pair', [0, '']), child: const Text('Arrêter')),
          ]),
          if (x.left > 0) ...[
            const SizedBox(height: 6),
            Text(
              p.needsCode
                  ? 'Laisse l\'appareil allumé : l\'échange prend quelques secondes.'
                  : x.removing ? 'Appuie une fois sur le bouton de l\'appareil, ou trois fois vite : il quitte le réseau auquel il était lié.' : howToPair(p),
              style: const TextStyle(color: Palette.muted, fontSize: 13, height: 1.4),
            ),
          ],
          if (x.question.isNotEmpty) ...[
            const SizedBox(height: 12),
            Text(x.question, style: const TextStyle(fontWeight: FontWeight.w600)),
            const SizedBox(height: 8),
            if (x.questionKind == 'yes')
              Row(children: [
                FilledButton(onPressed: () => _send('native_answer', ['oui']), child: const Text('Oui')),
                const SizedBox(width: 10),
                TextButton(onPressed: () => _send('native_answer', ['non']), child: const Text('Non')),
              ])
            else
              Row(children: [
                Expanded(child: TextField(key: const Key('net-answer'), controller: _answer, autocorrect: false, decoration: InputDecoration(hintText: x.hint))),
                const SizedBox(width: 10),
                FilledButton(
                  onPressed: () {
                    final text = _answer.text.trim();
                    _answer.clear();
                    unawaited(_send('native_answer', [text]));
                  },
                  child: const Text('Valider'),
                ),
              ]),
          ],
        ]),
      );

  Widget _removeButton(NetView v) => TextButton(
        style: TextButton.styleFrom(foregroundColor: Palette.crit, alignment: Alignment.centerLeft),
        onPressed: _busy ? null : () => _remove(v),
        child: Text(p.needsStick ? 'Retirer ce réseau' : 'Retirer ${p.label}'),
      );

  Future<void> _remove(NetView v) async {
    final gone = switch (v.devices) {
      0 => 'Aucun appareil n\'en dépend.',
      1 => 'Son appareil quitte HomeSmart, avec ses réglages et ses programmes.',
      final n => 'Ses $n appareils quittent HomeSmart, avec leurs réglages et leurs programmes.',
    };
    final stays = p.needsStick
        ? ' Le réseau, lui, reste sur la clé : si tu la remets, ses appareils reviennent sans être ajoutés de nouveau.'
        : p == Protocol.matter && v.devices > 0
            ? ' Ils continuent de marcher avec leurs autres applications.'
            : p == Protocol.mqtt && v.port.isEmpty
            ? ' Le serveur MQTT s\'arrête et son mot de passe est oublié : si tu le remets, il faudra donner le nouveau à tes appareils.'
            : '';
    if (await confirm(context, title: p.needsStick ? 'Retirer le réseau ${p.label} ?' : 'Retirer ${p.label} ?', message: '$gone$stays', action: 'Retirer', danger: true) && mounted) {
      await _send('native_remove', const [], '${p.label} retiré');
    }
  }

  /// Région radio de la clé : une liste, puis une confirmation.
  Future<void> _region(NetView v) async {
    final r = await showModalBottomSheet<String>(
      context: context,
      showDragHandle: true,
      builder: (context) => SafeArea(
        child: ListView(shrinkWrap: true, children: [
          for (final r in v.regions)
            ListTile(
              title: Text(r),
              trailing: r == v.region ? const Icon(Icons.check_rounded, color: Palette.accent) : null,
              onTap: () => Navigator.of(context).pop(r),
            ),
        ]),
      ),
    );
    if (r == null || r == v.region || !mounted) return;
    final ok = await confirm(
      context,
      title: 'Régler la clé sur « $r » ?',
      message: 'Prends la région de ton pays : émettre sur les fréquences d\'une autre y est interdit. La clé redémarre, puis le réseau revient avec ses appareils.'
          '${v.devices > 0 ? ' Les appareils déjà ajoutés ne répondront plus s\'ils ont été vendus pour une autre région.' : ''}',
      action: 'Changer',
      danger: v.devices > 0,
    );
    if (ok && mounted) {
      await _send('native_region', [r], 'Région radio : $r');
    }
  }

  Future<void> _reset() async {
    final ok = await confirm(
      context,
      title: 'Repartir d\'un réseau neuf ?',
      message: 'Le réseau ${p.label} de la clé est remplacé. Tous ses appareils sont oubliés, avec leurs réglages et leurs programmes : il faudra réinitialiser et ajouter chacun d\'eux.',
      action: 'Repartir de zéro',
      danger: true,
    );
    if (ok && mounted) {
      await _send('native_reset', const [], 'Réseau neuf : ajoute tes appareils');
    }
  }
}
