/// Formulaires des intégrations : chaque champ est dessiné d'après la description que le serveur en
/// donne ; une étape peut être un formulaire, un menu, une attente (bouton à presser) ou la fin.
library;

import 'dart:async';

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../api/client.dart';
import '../api/ha.dart';
import 'common.dart';
import 'theme.dart';

/// Nombre tapé à la française ou non : « 12,5 », « 12.5 ».
double? parseNumber(String s) => double.tryParse(s.trim().replaceAll(RegExp(r'\s'), '').replaceAll(',', '.'));

/// Les champs d'un formulaire ; `draft` reçoit les réponses.
class HaFields extends StatefulWidget {
  const HaFields({super.key, required this.fields, required this.draft, this.errors = const {}});
  final List<HaField> fields;
  final Map<String, Object?> draft;
  final Map<String, String> errors;

  @override
  State<HaFields> createState() => _HaFieldsState();
}

class _HaFieldsState extends State<HaFields> {
  Map<String, Object?> get draft => widget.draft;

  void _put(HaField f, Object? v) => setState(() {
        if (v == null || v == '') {
          draft.remove(f.key);
        } else {
          draft[f.key] = v;
        }
      });

  @override
  Widget build(BuildContext context) => Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [for (final f in widget.fields) Padding(padding: const EdgeInsets.only(bottom: 16), child: _field(f))],
      );

  Widget _field(HaField f) {
    final error = widget.errors[f.key];
    final body = _input(f);
    return Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
      body,
      if (f.help.isNotEmpty && f.kind != 'bool' && f.kind != 'section')
        Padding(padding: const EdgeInsets.only(top: 6), child: Text(f.help, style: const TextStyle(color: Palette.faint, fontSize: 13))),
      if (error != null) Padding(padding: const EdgeInsets.only(top: 6), child: Text(error, style: const TextStyle(color: Palette.crit, fontSize: 13))),
    ]);
  }

  Widget _title(HaField f) => Padding(
        padding: const EdgeInsets.only(bottom: 6),
        child: Text(f.required ? f.label : '${f.label} (facultatif)', style: const TextStyle(fontSize: 14, color: Palette.muted)),
      );

  Widget _text(HaField f, {String? hint, int lines = 1, String Function(Object?)? show, TextInputType? keyboard}) => _TextInput(
        key: Key('field-${f.key}'),
        label: f.required ? f.label : '${f.label} (facultatif)',
        hint: hint,
        lines: lines,
        keyboard: keyboard,
        first: (show ?? shown)(draft[f.key]),
        secret: f.secret,
        saved: f.secret && f.value == mask,
        onChanged: (v) => _put(f, v),
      );

  Widget _input(HaField f) {
    final value = draft[f.key];
    switch (f.kind) {
      case 'section':
        final inner = value is Map ? value.cast<String, Object?>() : <String, Object?>{};
        draft[f.key] = inner;
        return ExpansionTile(
          title: Text(f.label),
          subtitle: f.help.isEmpty ? null : Text(f.help, style: const TextStyle(color: Palette.faint, fontSize: 13)),
          initiallyExpanded: f.open,
          tilePadding: EdgeInsets.zero,
          childrenPadding: const EdgeInsets.only(top: 8),
          children: [HaFields(fields: f.fields, draft: inner, errors: widget.errors)],
        );
      case 'bool':
        return SwitchListTile(
          contentPadding: EdgeInsets.zero,
          title: Text(f.label),
          subtitle: f.help.isEmpty ? null : Text(f.help, style: const TextStyle(color: Palette.faint, fontSize: 13)),
          value: value == true,
          onChanged: (v) => _put(f, v),
        );
      case 'number':
        if (f.slider && f.min != null && f.max != null) {
          return Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
            _title(f),
            LevelSlider(
              value: value is num ? value.toDouble() : f.min!,
              min: f.min!,
              max: f.max!,
              step: f.step ?? 1,
              unit: f.unit,
              onDone: (v) => _put(f, v),
            ),
          ]);
        }
        final bounds = f.min != null && f.max != null ? 'de ${shown(f.min)} à ${shown(f.max)}${f.unit == null ? '' : ' ${f.unit}'}' : f.unit;
        return _text(f, hint: bounds, show: (v) => shown(v).replaceAll('.', ','), keyboard: const TextInputType.numberWithOptions(decimal: true, signed: true));
      case 'choice':
        return Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
          _title(f),
          HaChoice(options: f.options, value: value, onChanged: (v) => _put(f, v)),
          if (f.custom) Padding(padding: const EdgeInsets.only(top: 8), child: _TextInput(label: 'ou une autre valeur', first: '', onChanged: (v) => _put(f, v))),
        ]);
      case 'multi':
        final chosen = [...(value is List ? value : const <Object?>[])];
        return Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
          _title(f),
          for (final o in f.options)
            CheckboxListTile(
              contentPadding: EdgeInsets.zero,
              dense: true,
              title: Text(o.label),
              value: chosen.any((v) => same(v, o.value)),
              onChanged: (on) {
                chosen.removeWhere((v) => same(v, o.value));
                if (on ?? false) {
                  chosen.add(o.value);
                }
                setState(() => draft[f.key] = chosen);
              },
            ),
        ]);
      case 'list':
        return _text(f, hint: 'une valeur par ligne', lines: 3, show: (v) => v is List ? v.map(shown).join('\n') : shown(v));
      case 'json':
        return _text(f, hint: '{ }', lines: 3);
      case 'date':
        return _text(f, hint: '2026-12-31');
      case 'time':
        return _text(f, hint: '18:30:00');
      case 'datetime':
        return _text(f, hint: '2026-12-31 18:30:00');
      case 'duration':
        final d = value is Map ? value.cast<String, Object?>() : <String, Object?>{};
        final secs = value is num ? value.toInt() : null;
        final parts = secs != null
            ? {'hours': secs ~/ 3600, 'minutes': secs % 3600 ~/ 60, 'seconds': secs % 60}
            : {for (final k in const ['hours', 'minutes', 'seconds']) k: d[k] is num ? (d[k]! as num).toInt() : 0};
        return _Parts(
          title: _title(f),
          labels: const {'hours': 'Heures', 'minutes': 'Minutes', 'seconds': 'Secondes'},
          values: parts,
          onChanged: (v) => _put(f, {for (final e in v.entries) e.key: (e.value ?? 0).round()}),
        );
      case 'location':
        final d = value is Map ? value.cast<String, Object?>() : <String, Object?>{};
        return _Parts(
          title: _title(f),
          labels: const {'latitude': 'Latitude', 'longitude': 'Longitude', 'radius': 'Rayon (m)'},
          values: {for (final k in const ['latitude', 'longitude', 'radius']) k: d[k] is num ? d[k]! as num : null},
          onChanged: (v) => _put(f, {for (final e in v.entries) if (e.value != null) e.key: e.value}),
        );
      case 'rgb':
        final c = [for (final x in value is List ? value : const []) if (x is num) x.toInt()];
        final hsv = HSVColor.fromColor(c.length == 3 ? Color.fromARGB(255, c[0], c[1], c[2]) : Colors.white);
        return Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
          _title(f),
          ColourPad(
            value: (hsv.hue, hsv.saturation * 100),
            onDone: (h, s) {
              final x = HSVColor.fromAHSV(1, h % 360, s / 100, 1).toColor();
              _put(f, [(x.r * 255).round(), (x.g * 255).round(), (x.b * 255).round()]);
            },
          ),
        ]);
      case 'qr':
        return const Text('Un code QR est à scanner : fais cet ajout depuis le client de bureau, il l\'affiche.', style: TextStyle(color: Palette.warn));
      case 'constant':
        return Text(f.label.isEmpty ? shown(f.value) : '${f.label} : ${shown(f.value)}', style: const TextStyle(color: Palette.muted));
      case 'unsupported':
        return Text('${f.label} : ce réglage n\'existe que dans Home Assistant, il garde sa valeur.', style: const TextStyle(color: Palette.muted, fontSize: 13));
      default:
        return _text(f, lines: f.long ? 3 : 1);
    }
  }
}

/// Champ de texte qui garde ce qui est tapé. Un secret déjà enregistré se remplace en entier ;
/// laissé vide, il ne change pas.
class _TextInput extends StatefulWidget {
  const _TextInput({super.key, required this.label, required this.first, required this.onChanged, this.hint, this.lines = 1, this.secret = false, this.saved = false, this.keyboard});
  final String label;
  final String first;
  final String? hint;
  final int lines;
  final bool secret;
  final bool saved;
  final TextInputType? keyboard;
  final ValueChanged<String> onChanged;

  @override
  State<_TextInput> createState() => _TextInputState();
}

class _TextInputState extends State<_TextInput> {
  late final _text = TextEditingController(text: widget.first);
  late final _focus = FocusNode()..addListener(_onFocus);
  bool _show = false;

  void _onFocus() {
    if (!widget.saved) {
      return;
    }
    if (_focus.hasFocus && _text.text == mask) {
      _text.clear();
      widget.onChanged('');
    } else if (!_focus.hasFocus && _text.text.isEmpty) {
      _text.text = mask;
      widget.onChanged(mask);
    }
  }

  @override
  void dispose() {
    _text.dispose();
    _focus.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => TextField(
        controller: _text,
        focusNode: _focus,
        obscureText: widget.secret && !_show,
        autocorrect: false,
        enableSuggestions: !widget.secret,
        minLines: widget.lines,
        maxLines: widget.secret ? 1 : (widget.lines > 1 ? 8 : 1),
        keyboardType: widget.keyboard,
        decoration: InputDecoration(
          labelText: widget.label,
          hintText: widget.hint,
          suffixIcon: widget.secret
              ? IconButton(tooltip: _show ? 'Masquer' : 'Voir', icon: Icon(_show ? Icons.visibility_off_rounded : Icons.visibility_rounded), onPressed: () => setState(() => _show = !_show))
              : null,
        ),
        onChanged: widget.onChanged,
      );
}

/// Plusieurs nombres côte à côte (durée, position).
class _Parts extends StatelessWidget {
  const _Parts({required this.title, required this.labels, required this.values, required this.onChanged});
  final Widget title;
  final Map<String, String> labels;
  final Map<String, num?> values;
  final ValueChanged<Map<String, num?>> onChanged;

  @override
  Widget build(BuildContext context) => Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
        title,
        Row(children: [
          for (final (i, l) in labels.entries.indexed) ...[
            if (i > 0) const SizedBox(width: 8),
            Expanded(
              child: _TextInput(
                key: ValueKey(l.key),
                label: l.value,
                first: shown(values[l.key]).replaceAll('.', ','),
                keyboard: const TextInputType.numberWithOptions(decimal: true, signed: true),
                onChanged: (t) => onChanged({...values, l.key: parseNumber(t)}),
              ),
            ),
          ],
        ]),
      ]);
}

/// Un choix : boutons s'il y en a peu, liste à ouvrir sinon.
class HaChoice extends StatelessWidget {
  const HaChoice({super.key, required this.options, required this.value, required this.onChanged});
  final List<HaOption> options;
  final Object? value;
  final ValueChanged<Object?>? onChanged;

  @override
  Widget build(BuildContext context) {
    final at = options.indexWhere((o) => same(o.value, value));
    if (options.length <= 5) {
      return Wrap(spacing: 8, runSpacing: 4, children: [
        for (final (i, o) in options.indexed)
          ChoiceChip(
            label: Text(o.label),
            selected: i == at,
            showCheckmark: false,
            side: BorderSide(color: i == at ? Palette.accent : Palette.line),
            onSelected: onChanged == null ? null : (_) => onChanged!(o.value),
          ),
      ]);
    }
    return OutlinedButton(
      style: OutlinedButton.styleFrom(foregroundColor: Palette.text, side: const BorderSide(color: Palette.line), padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 14)),
      onPressed: onChanged == null ? null : () => _open(context, at),
      child: Row(children: [
        Expanded(child: Text(at < 0 ? (shown(value).isEmpty ? 'Choisir' : shown(value)) : options[at].label, overflow: TextOverflow.ellipsis)),
        const Icon(Icons.expand_more_rounded, color: Palette.muted),
      ]),
    );
  }

  Future<void> _open(BuildContext context, int at) async {
    final i = await showModalBottomSheet<int>(
      context: context,
      backgroundColor: Palette.surface,
      isScrollControlled: true,
      builder: (c) => DraggableScrollableSheet(
        expand: false,
        initialChildSize: 0.6,
        builder: (c, scroll) => ListView.builder(
          controller: scroll,
          itemCount: options.length,
          itemBuilder: (c, i) => ListTile(
            title: Text(options[i].label),
            trailing: i == at ? const Icon(Icons.check_rounded, color: Palette.accent) : null,
            onTap: () => Navigator.pop(c, i),
          ),
        ),
      ),
    );
    if (i != null) {
      onChanged?.call(options[i].value);
    }
  }
}

/// Curseur qui n'envoie sa valeur qu'au lâcher (une commande, pas cent).
class LevelSlider extends StatefulWidget {
  const LevelSlider({super.key, required this.value, required this.min, required this.max, required this.step, required this.onDone, this.unit});
  final double value;
  final double min;
  final double max;
  final double step;
  final String? unit;
  final ValueChanged<num>? onDone;

  @override
  State<LevelSlider> createState() => _LevelSliderState();
}

class _LevelSliderState extends State<LevelSlider> {
  double? _dragging;

  @override
  Widget build(BuildContext context) {
    final w = widget;
    final step = w.step > 0 ? w.step : 1.0;
    final whole = step == step.roundToDouble();
    final max = w.max > w.min ? w.max : w.min + 1;
    final v = (_dragging ?? w.value).clamp(w.min, max).toDouble();
    num snap(double x) {
      final s = ((x / step).round() * step).clamp(w.min, max);
      return whole ? s.round() : double.parse(s.toStringAsFixed(3));
    }

    final n = snap(v);
    return Row(children: [
      Expanded(
        child: Slider(
          value: v,
          min: w.min,
          max: max,
          onChanged: w.onDone == null ? null : (x) => setState(() => _dragging = x),
          onChangeEnd: (x) {
            w.onDone?.call(snap(x));
            // La valeur demandée reste affichée jusqu'à la réponse de l'appareil.
            Timer(const Duration(seconds: 2), () {
              if (mounted) {
                setState(() => _dragging = null);
              }
            });
          },
        ),
      ),
      SizedBox(
        width: 74,
        child: Text('${whole ? n : fr(n, step < 0.1 ? 2 : 1)}${w.unit == null ? '' : ' ${w.unit}'}', textAlign: TextAlign.right, style: const TextStyle(color: Palette.muted, fontSize: 13)),
      ),
    ]);
  }
}

/// Choix d'une couleur : teinte de gauche à droite, blanc vers le bas.
class ColourPad extends StatefulWidget {
  const ColourPad({super.key, required this.value, required this.onDone});

  /// Teinte (0 à 360) et saturation (0 à 100).
  final (double, double)? value;
  final void Function(double hue, double saturation)? onDone;

  @override
  State<ColourPad> createState() => _ColourPadState();
}

class _ColourPadState extends State<ColourPad> {
  (double, double)? _dragging;

  @override
  Widget build(BuildContext context) => LayoutBuilder(builder: (context, box) {
        const height = 130.0;
        void move(Offset p) => setState(() => _dragging = ((p.dx / box.maxWidth).clamp(0.0, 1.0) * 360, (1 - (p.dy / height).clamp(0.0, 1.0)) * 100));
        void done() {
          final d = _dragging;
          if (d != null) {
            widget.onDone?.call(d.$1.roundToDouble(), d.$2.roundToDouble());
          }
        }

        final at = _dragging ?? widget.value;
        return GestureDetector(
          onPanDown: widget.onDone == null ? null : (d) => move(d.localPosition),
          onPanUpdate: widget.onDone == null ? null : (d) => move(d.localPosition),
          onPanEnd: (_) => done(),
          onTapUp: (_) => done(),
          child: SizedBox(
            height: height,
            child: Stack(children: [
              Positioned.fill(
                child: DecoratedBox(
                  decoration: BoxDecoration(
                    borderRadius: BorderRadius.circular(14),
                    gradient: LinearGradient(colors: [for (var h = 0; h <= 360; h += 60) HSVColor.fromAHSV(1, h % 360, 1, 1).toColor()]),
                  ),
                ),
              ),
              Positioned.fill(
                child: DecoratedBox(
                  decoration: BoxDecoration(
                    borderRadius: BorderRadius.circular(14),
                    gradient: const LinearGradient(begin: Alignment.topCenter, end: Alignment.bottomCenter, colors: [Color(0x00FFFFFF), Color(0xFFFFFFFF)]),
                  ),
                ),
              ),
              if (at != null)
                Positioned(
                  left: (at.$1 / 360 * box.maxWidth - 13).clamp(0.0, box.maxWidth - 26),
                  top: ((1 - at.$2 / 100) * height - 13).clamp(0.0, height - 26),
                  child: Container(
                    width: 26,
                    height: 26,
                    decoration: BoxDecoration(
                      shape: BoxShape.circle,
                      color: HSVColor.fromAHSV(1, at.$1 % 360, (at.$2 / 100).clamp(0, 1), 1).toColor(),
                      border: Border.all(color: Colors.white, width: 3),
                      boxShadow: const [BoxShadow(color: Color(0x66000000), blurRadius: 4)],
                    ),
                  ),
                ),
            ]),
          ),
        );
      });
}

/// Formulaire d'une intégration, étape par étape. Rend `true` si l'ajout ou le changement est fait.
class HaFormPage extends StatefulWidget {
  const HaFormPage({super.key, required this.client, required this.what});
  final HomeSmartClient client;

  /// Ce qu'on ouvre : `{'kind': 'add', 'domain': 'hue'}`, `{'kind': 'options', 'entry': …}`…
  final Map<String, Object?> what;

  @override
  State<HaFormPage> createState() => _HaFormPageState();
}

class _HaFormPageState extends State<HaFormPage> {
  HaForm? _form;
  Map<String, Object?> _draft = {};
  bool _busy = true;
  String? _error;

  /// Nouvelle étape : ses champs repartent de zéro.
  int _step = 0;

  HomeSmartClient get client => widget.client;

  @override
  void initState() {
    super.initState();
    unawaited(_run(client.haOpen(widget.what)));
  }

  @override
  void dispose() {
    final f = _form;
    if (f != null && !f.over) {
      unawaited(client.call('ha_abort', [f.flow]).catchError((_) => null));
    }
    super.dispose();
  }

  Future<void> _run(Future<HaForm> next) async {
    try {
      final form = await next;
      if (!mounted) {
        if (!form.over) {
          await client.call('ha_abort', [form.flow]).catchError((_) => null);
        }
        return;
      }
      final old = _form;
      final again = old != null && old.kind == form.kind && form.errors.isNotEmpty && old.fields.map((f) => f.key).join('|') == form.fields.map((f) => f.key).join('|');
      setState(() {
        if (!again) {
          _draft = HaField.initial(form.fields);
          _step++;
        }
        _form = form;
        _busy = false;
        _error = null;
      });
      if (form.kind == 'progress') {
        // Le serveur attend l'appareil et répond dès que c'est bon.
        _next(null);
      }
    } on CallError catch (e) {
      if (mounted) {
        setState(() {
          _busy = false;
          _error = e.message;
        });
      }
    }
  }

  void _next(Object? input) {
    setState(() => _busy = true);
    unawaited(_run(client.haNext(_form!.flow, input)));
  }

  void _submit() {
    final f = _form!;
    final m = HaField.missing(f.fields, _draft);
    if (m != null) {
      setState(() => _error = 'Il manque « ${m.label} ».');
      return;
    }
    FocusManager.instance.primaryFocus?.unfocus();
    _next(_draft);
  }

  @override
  Widget build(BuildContext context) {
    final f = _form;
    return Scaffold(
      appBar: AppBar(title: Text(f?.integration ?? 'Intégration', style: const TextStyle(fontWeight: FontWeight.w700))),
      body: f == null
          ? (_error == null ? const Waiting('Préparation : la première fois, l\'intégration\ntélécharge ce qu\'il lui faut.') : Center(child: Padding(padding: const EdgeInsets.all(24), child: Text(_error!, textAlign: TextAlign.center, style: const TextStyle(color: Palette.crit)))))
          : ListView(key: const Key('ha-form'), padding: const EdgeInsets.fromLTRB(18, 8, 18, 28), children: _content(f)),
    );
  }

  List<Widget> _content(HaForm f) {
    final title = switch (f.kind) {
      'done' => 'C\'est fait',
      'abort' => 'Pas possible',
      _ => f.title,
    };
    final mine = [for (final d in client.haDevices) if (f.entry != null && d.entry == f.entry) d];
    return [
      if (title.isNotEmpty && title != f.integration) Text(title, style: const TextStyle(fontSize: 20, fontWeight: FontWeight.w700)),
      if (f.text.isNotEmpty) Padding(padding: const EdgeInsets.only(top: 6), child: Text(f.text, style: const TextStyle(color: Palette.muted, height: 1.4))),
      const SizedBox(height: 18),
      ...switch (f.kind) {
        'form' => [
            HaFields(key: ValueKey(_step), fields: f.fields, draft: _draft, errors: f.errors),
          ],
        'menu' => [
            for (final o in f.options)
              Padding(
                padding: const EdgeInsets.only(bottom: 10),
                child: OutlinedButton(
                  style: OutlinedButton.styleFrom(foregroundColor: Palette.text, side: const BorderSide(color: Palette.line), padding: const EdgeInsets.all(16), alignment: Alignment.centerLeft),
                  onPressed: _busy ? null : () => _next({'next_step_id': o.value}),
                  child: Text(o.label),
                ),
              ),
          ],
        'progress' => [
            if (_error == null) const Waiting('HomeSmart continue dès que c\'est bon.') else FilledButton(onPressed: () => _next(null), child: const Text('Réessayer')),
          ],
        'external' => [
            const Text('Cette intégration se connecte sur la page web du fabricant. Copie son adresse et ouvre-la dans ton navigateur.', style: TextStyle(color: Palette.muted)),
            const SizedBox(height: 12),
            if (f.url != null)
              OutlinedButton(
                onPressed: () {
                  unawaited(Clipboard.setData(ClipboardData(text: f.url!)));
                  toast(context, 'Adresse copiée');
                },
                child: const Text('Copier l\'adresse'),
              ),
          ],
        'done' => [
            Text(
              f.entry == null
                  ? 'Le changement est pris en compte.'
                  : mine.isEmpty
                      ? 'L\'intégration est ajoutée. Ses appareils arrivent avec les autres dès qu\'ils répondent.'
                      : 'Ajouté : ${mine.map((d) => d.name).join(', ')}.',
              style: const TextStyle(color: Palette.muted),
            ),
          ],
        _ => const <Widget>[],
      },
      if (f.errors['base'] case final base?) Text(base, style: const TextStyle(color: Palette.crit)),
      if (_error != null) Text(_error!, style: const TextStyle(color: Palette.crit)),
      const SizedBox(height: 12),
      if (f.kind == 'form')
        FilledButton(
          key: const Key('ha-next'),
          onPressed: _busy ? null : _submit,
          child: _busy ? const SizedBox(width: 20, height: 20, child: CircularProgressIndicator(strokeWidth: 2.5)) : const Text('Continuer'),
        ),
      if (f.kind == 'external') FilledButton(onPressed: _busy ? null : () => _next(null), child: const Text('C\'est fait')),
      if (f.over) FilledButton(key: const Key('ha-close'), onPressed: () => Navigator.pop(context, f.kind == 'done'), child: const Text('Fermer')),
    ];
  }
}
