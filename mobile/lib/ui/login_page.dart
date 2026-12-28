/// Connexion : adresse du serveur, identifiant, mot de passe ; comparaison de l'empreinte du
/// certificat à la première connexion (ou s'il a changé).
library;

import 'package:material_ui/material_ui.dart';

import '../api/client.dart';
import '../api/protocol.dart';
import '../platform/platform.dart';
import 'common.dart';
import 'theme.dart';

class LoginPage extends StatefulWidget {
  const LoginPage({super.key, required this.client, this.initialServer});
  final HomeSmartClient client;

  /// Adresse proposée (essais).
  final String? initialServer;

  @override
  State<LoginPage> createState() => _LoginPageState();
}

class _LoginPageState extends State<LoginPage> {
  late final _server = TextEditingController(text: widget.client.profile.server.isNotEmpty ? widget.client.profile.server : (widget.initialServer ?? ''));
  late final _user = TextEditingController(text: widget.client.profile.user);
  final _password = TextEditingController();
  final _code = TextEditingController();
  late bool _remember = widget.client.profile.remember;
  bool _hidden = true;
  String? _error;

  HomeSmartClient get client => widget.client;

  @override
  void dispose() {
    _server.dispose();
    _user.dispose();
    _password.dispose();
    _code.dispose();
    super.dispose();
  }

  Future<void> _submit() async {
    setState(() => _error = null);
    if (_user.text.trim().isEmpty || _password.text.isEmpty) {
      setState(() => _error = 'Indique l\'identifiant et le mot de passe');
      return;
    }
    try {
      await client.login(server: _server.text, user: _user.text, password: _password.text, remember: _remember);
      _password.clear();
    } on EndpointError catch (e) {
      setState(() => _error = e.message);
    }
  }

  @override
  Widget build(BuildContext context) {
    final s = client.state;
    final busy = s.phase == LinkPhase.connecting;
    final error = _error ??
        switch (s.phase) {
          LinkPhase.denied => s.retryAfterS != null ? '${s.reason} (réessaie dans ${duration(s.retryAfterS!)})' : s.reason,
          LinkPhase.loggedOut => s.reason,
          _ => null,
        };
    return Scaffold(
      body: SafeArea(
        child: Center(
          child: SingleChildScrollView(
            padding: const EdgeInsets.all(24),
            child: ConstrainedBox(
              constraints: const BoxConstraints(maxWidth: 440),
              child: Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
                const Icon(Icons.home_rounded, color: Palette.accent, size: 52),
                const SizedBox(height: 10),
                const Text('HomeSmart', textAlign: TextAlign.center, style: TextStyle(fontSize: 28, fontWeight: FontWeight.w700)),
                const SizedBox(height: 4),
                const Text('Ta maison, sans cloud', textAlign: TextAlign.center, style: TextStyle(color: Palette.muted)),
                const SizedBox(height: 28),
                if (s.phase == LinkPhase.untrusted) _untrusted(s),
                if (s.phase == LinkPhase.changed) _changed(s),
                if (s.phase == LinkPhase.needCode) _needCode(s),
                if (!const [LinkPhase.untrusted, LinkPhase.changed, LinkPhase.needCode].contains(s.phase)) ..._form(busy),
                if (error != null && !const [LinkPhase.untrusted, LinkPhase.changed, LinkPhase.needCode].contains(s.phase)) ...[
                  const SizedBox(height: 16),
                  Text(error, key: const Key('login-error'), textAlign: TextAlign.center, style: const TextStyle(color: Palette.crit)),
                ],
              ]),
            ),
          ),
        ),
      ),
    );
  }

  List<Widget> _form(bool busy) => [
        // Dans un navigateur, l'app est une page du serveur : son adresse est connue.
        if (pageEndpoint == null) ...[
          TextField(
            key: const Key('server'),
            controller: _server,
            enabled: !busy,
            keyboardType: TextInputType.url,
            autocorrect: false,
            decoration: const InputDecoration(labelText: 'Adresse du serveur', hintText: '192.168.1.10 ou https://maison.exemple.fr', prefixIcon: Icon(Icons.dns_rounded)),
          ),
          const SizedBox(height: 12),
        ],
        TextField(
          key: const Key('user'),
          controller: _user,
          enabled: !busy,
          autocorrect: false,
          textInputAction: TextInputAction.next,
          decoration: const InputDecoration(labelText: 'Identifiant', prefixIcon: Icon(Icons.person_rounded)),
        ),
        const SizedBox(height: 12),
        TextField(
          key: const Key('password'),
          controller: _password,
          enabled: !busy,
          obscureText: _hidden,
          autocorrect: false,
          enableSuggestions: false,
          onSubmitted: (_) => _submit(),
          decoration: InputDecoration(
            labelText: 'Mot de passe',
            prefixIcon: const Icon(Icons.lock_rounded),
            suffixIcon: IconButton(icon: Icon(_hidden ? Icons.visibility_rounded : Icons.visibility_off_rounded), onPressed: () => setState(() => _hidden = !_hidden)),
          ),
        ),
        const SizedBox(height: 6),
        SwitchListTile(
          contentPadding: EdgeInsets.zero,
          value: _remember,
          onChanged: busy ? null : (v) => setState(() => _remember = v),
          title: const Text('Rester connecté'),
          subtitle: const Text('Sinon, la session s\'arrête quand l\'app est fermée', style: TextStyle(color: Palette.faint, fontSize: 12)),
        ),
        const SizedBox(height: 12),
        FilledButton(
          key: const Key('login'),
          style: FilledButton.styleFrom(minimumSize: const Size.fromHeight(50)),
          onPressed: busy ? null : _submit,
          child: busy
              ? const SizedBox(width: 22, height: 22, child: CircularProgressIndicator(strokeWidth: 2.5, color: Palette.onAccent))
              : const Text('Se connecter', style: TextStyle(fontSize: 16, fontWeight: FontWeight.w600)),
        ),
        if (busy) ...[
          const SizedBox(height: 8),
          TextButton(onPressed: client.cancel, child: const Text('Annuler')),
        ],
      ];

  Widget _panel({required Color color, required IconData icon, required String title, required List<Widget> children}) => Card(
        child: Padding(
          padding: const EdgeInsets.all(18),
          child: Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
            Row(children: [
              Icon(icon, color: color),
              const SizedBox(width: 10),
              Expanded(child: Text(title, style: TextStyle(fontSize: 17, fontWeight: FontWeight.w700, color: color))),
            ]),
            const SizedBox(height: 12),
            ...children,
          ]),
        ),
      );

  Widget _fp(String fp) => Container(
        padding: const EdgeInsets.all(12),
        decoration: BoxDecoration(color: Palette.bg, borderRadius: BorderRadius.circular(10)),
        child: SelectableText(fingerprintLines(fp), key: const Key('fingerprint'), style: const TextStyle(fontFamily: 'monospace', fontSize: 13, height: 1.5)),
      );

  Widget _untrusted(LinkState s) => _panel(
        color: Palette.accent,
        icon: Icons.verified_user_rounded,
        title: 'Première connexion à ce serveur',
        children: [
          Text('Compare cette empreinte avec celle de ton serveur (affichée à l\'installation, par « sudo homesmart-admin fingerprint », ou dans la page Sécurité du client de bureau).',
              style: const TextStyle(color: Palette.muted)),
          const SizedBox(height: 12),
          _fp(s.fingerprint ?? ''),
          const SizedBox(height: 16),
          FilledButton(
            key: const Key('trust'),
            onPressed: () => client.trust(s.fingerprint ?? ''),
            child: const Text('Elle est identique : se connecter'),
          ),
          TextButton(onPressed: client.cancel, child: const Text('Elle est différente : annuler')),
        ],
      );

  void _sendCode() {
    if (_code.text.replaceAll(RegExp(r'[^0-9A-Za-z]'), '').length < 6) {
      return;
    }
    client.submitCode(_code.text);
    _code.clear();
  }

  Widget _needCode(LinkState s) => _panel(
        color: Palette.accent,
        icon: Icons.phonelink_lock_rounded,
        title: 'Double authentification',
        children: [
          const Text('Tape le code à 6 chiffres de ton application (Aegis, 2FAS, Google Authenticator…), ou l\'un de tes codes de secours.',
              style: TextStyle(color: Palette.muted)),
          const SizedBox(height: 14),
          TextField(
            key: const Key('code'),
            controller: _code,
            autofocus: true,
            keyboardType: TextInputType.number,
            autofillHints: const [AutofillHints.oneTimeCode],
            autocorrect: false,
            enableSuggestions: false,
            maxLength: 11,
            textAlign: TextAlign.center,
            style: const TextStyle(fontSize: 24, letterSpacing: 6, fontWeight: FontWeight.w600),
            onSubmitted: (_) => _sendCode(),
            decoration: const InputDecoration(hintText: '123 456', counterText: ''),
          ),
          if (s.reason != null) ...[
            const SizedBox(height: 8),
            Text(s.reason!, key: const Key('code-error'), textAlign: TextAlign.center, style: const TextStyle(color: Palette.crit)),
          ],
          const SizedBox(height: 14),
          FilledButton(key: const Key('send-code'), onPressed: _sendCode, child: const Text('Valider')),
          TextButton(onPressed: client.cancel, child: const Text('Annuler')),
        ],
      );

  Widget _changed(LinkState s) => _panel(
        color: Palette.crit,
        icon: Icons.gpp_bad_rounded,
        title: 'Le certificat du serveur a changé',
        children: [
          const Text('Si tu n\'as pas réinstallé ni changé le certificat du serveur, ne continue pas : quelqu\'un peut se faire passer pour lui.',
              style: TextStyle(color: Palette.text)),
          const SizedBox(height: 12),
          const Text('Retenue', style: TextStyle(color: Palette.muted, fontSize: 12)),
          const SizedBox(height: 4),
          _fp(s.expected ?? ''),
          const SizedBox(height: 10),
          const Text('Présentée maintenant', style: TextStyle(color: Palette.muted, fontSize: 12)),
          const SizedBox(height: 4),
          _fp(s.fingerprint ?? ''),
          const SizedBox(height: 16),
          FilledButton(onPressed: client.cancel, child: const Text('Ne pas me connecter')),
          TextButton(
            style: TextButton.styleFrom(foregroundColor: Palette.crit),
            onPressed: () async {
              final ok = await confirm(context,
                  title: 'Accepter le nouveau certificat ?',
                  message: 'Seulement si tu as comparé la nouvelle empreinte avec celle du serveur.',
                  action: 'Accepter',
                  danger: true);
              if (ok) {
                await client.trust(s.fingerprint ?? '');
              }
            },
            child: const Text('J\'ai vérifié la nouvelle empreinte : l\'accepter'),
          ),
        ],
      );
}
