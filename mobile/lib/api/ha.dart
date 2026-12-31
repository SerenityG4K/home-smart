/// Intégrations Home Assistant, côté téléphone : appareils et leurs commandes, formulaires d'ajout.
/// Même forme que `src/ha/mod.rs`.
library;

double? _num(Object? v) => v is num ? v.toDouble() : null;
String _str(Object? v) => v is String ? v : '';
String? _strOr(Object? v) => v is String && v.isNotEmpty ? v : null;
bool _bool(Object? v) => v == true;
Map<String, Object?> _map(Object? v) => v is Map ? v.cast<String, Object?>() : const {};
List<Map<String, Object?>> _maps(Object? v) => [for (final e in v is List ? v : const []) if (e is Map) e.cast<String, Object?>()];

/// Un secret déjà enregistré ne revient jamais du serveur : il montre ces points à la place.
const mask = '••••••••';

/// Valeur en texte, sans guillemets.
String shown(Object? v) => switch (v) {
      null => '',
      double d when d == d.roundToDouble() => '${d.toInt()}',
      _ => '$v',
    };

/// Même valeur, qu'elle soit venue en texte ou en nombre.
bool same(Object? a, Object? b) => shown(a) == shown(b);

class HaOption {
  const HaOption(this.value, this.label);
  final Object? value;
  final String label;

  static List<HaOption> list(Object? v) => [for (final o in _maps(v)) HaOption(o['v'], _str(o['l']))];
}

/// Une commande d'une entité, prête à afficher.
class HaControl {
  const HaControl({required this.key, required this.kind, required this.label, this.value, this.min, this.max, this.step, this.unit, this.options = const [], this.secret = false, this.style});
  final String key;

  /// switch | range | choice | button | color | text | code | date | time | datetime
  final String kind;
  final String label;
  final Object? value;
  final double? min;
  final double? max;
  final double? step;
  final String? unit;
  final List<HaOption> options;
  final bool secret;
  final String? style;

  bool get isButton => kind == 'button' || kind == 'code';

  factory HaControl.fromJson(Map<String, Object?> j) => HaControl(
        key: _str(j['key']),
        kind: _str(j['type']),
        label: _str(j['label']),
        value: j['value'],
        min: _num(j['min']),
        max: _num(j['max']),
        step: _num(j['step']),
        unit: _strOr(j['unit']),
        options: HaOption.list(j['options']),
        secret: _bool(j['secret']),
        style: _strOr(j['style']),
      );

  HaControl named(String label) =>
      HaControl(key: key, kind: kind, label: label, value: value, min: min, max: max, step: step, unit: unit, options: options, secret: secret, style: style);
}

/// Une fonction de l'appareil (une « entité »).
class HaEntity {
  const HaEntity({required this.id, required this.kind, required this.name, required this.cat, required this.disabled, required this.ok, required this.state, required this.text, required this.controls, required this.info});
  final String id;
  final String kind;
  final String name;

  /// « » (usage courant), « config » (réglage) ou « diagnostic ».
  final String cat;
  final bool disabled;
  final bool ok;
  final String state;
  final String text;
  final List<HaControl> controls;
  final List<(String, String)> info;

  HaControl? control(String key) => controls.where((c) => c.key == key).firstOrNull;

  factory HaEntity.fromJson(Map<String, Object?> j) => HaEntity(
        id: _str(j['id']),
        kind: _str(j['kind']),
        name: _str(j['name']),
        cat: _str(j['cat']),
        disabled: _bool(j['disabled']),
        ok: _bool(j['ok']),
        state: _str(j['state']),
        text: _str(j['text']),
        controls: [for (final c in _maps(j['controls'])) HaControl.fromJson(c)],
        info: [for (final i in _maps(j['info'])) (_str(i['label']), _str(i['text']))],
      );
}

/// Un appareil venu d'une intégration.
class HaDevice {
  const HaDevice({
    required this.id,
    required this.entry,
    required this.integration,
    required this.name,
    required this.maker,
    required this.model,
    required this.version,
    required this.online,
    required this.main,
    required this.kind,
    required this.summary,
    required this.on,
    required this.entities,
    required this.room,
    required this.confirmOn,
    required this.confirmOff,
    required this.hidden,
  });
  final String id;
  final String entry;
  final String integration;
  final String name;
  final String maker;
  final String model;
  final String version;
  final bool online;
  final String? main;
  final String kind;
  final String summary;
  final bool? on;
  final List<HaEntity> entities;
  final String? room;
  final bool confirmOn;
  final bool confirmOff;
  final bool hidden;

  HaEntity? get mainEntity => entities.where((e) => e.id == main).firstOrNull;

  /// Allumé ; une enceinte sans marche/arrêt l'est pendant la lecture.
  bool get lit => on ?? const ['playing', 'buffering'].contains(mainEntity?.state);

  /// Un appui sur sa tuile peut l'allumer ou l'éteindre.
  bool get canSwitch {
    final e = mainEntity;
    return e != null && (e.control('on') != null || ((e.kind == 'climate' || e.kind == 'water_heater') && e.control('mode') != null));
  }

  /// Commandes d'usage courant, en plus de l'entité principale.
  List<HaEntity> get others => [for (final e in entities) if (e.cat.isEmpty && !e.disabled && e.id != main && e.controls.isNotEmpty) e];
  List<HaEntity> get settings => [for (final e in entities) if (e.cat.isNotEmpty && !e.disabled && e.controls.isNotEmpty) e];
  List<HaEntity> get measures => [for (final e in entities) if (!e.disabled && e.controls.isEmpty) e];

  factory HaDevice.fromJson(Map<String, Object?> j) => HaDevice(
        id: _str(j['id']),
        entry: _str(j['entry']),
        integration: _str(j['integration']),
        name: _str(j['name']),
        maker: _str(j['maker']),
        model: _str(j['model']),
        version: _str(j['version']),
        online: _bool(j['online']),
        main: _strOr(j['main']),
        kind: _str(j['kind']),
        summary: _str(j['summary']),
        on: j['on'] is bool ? j['on'] as bool : null,
        entities: [for (final e in _maps(j['entities'])) HaEntity.fromJson(e)],
        room: _strOr(j['room']),
        confirmOn: _bool(j['confirm_on']),
        confirmOff: _bool(j['confirm_off']),
        hidden: _bool(j['hidden']),
      );
}

/// Une intégration ajoutée.
class HaEntry {
  const HaEntry({required this.id, required this.title, required this.integration, required this.problem, required this.options, required this.reconfigure, required this.reauth, required this.adds});
  final String id;
  final String title;
  final String integration;

  /// Pourquoi elle ne marche pas ; vide si tout va bien.
  final String problem;
  final bool options;
  final bool reconfigure;
  final bool reauth;
  final List<HaOption> adds;

  factory HaEntry.fromJson(Map<String, Object?> j) => HaEntry(
        id: _str(j['id']),
        title: _str(j['title']),
        integration: _str(j['integration']),
        problem: _str(j['problem']),
        options: _bool(j['options']),
        reconfigure: _bool(j['reconfigure']),
        reauth: j['reauth'] != null,
        adds: HaOption.list(j['adds']),
      );
}

/// Un appareil vu sur le réseau, à ajouter.
class HaFound {
  const HaFound({required this.key, required this.name, required this.host, required this.integration});
  final String key;
  final String name;
  final String host;
  final String integration;
}

/// Mise à jour du module : ce qui est proposé, en cours, ou qui n'a pas abouti.
class HaUpdate {
  const HaUpdate({this.version, this.page, this.refused = false, this.later, this.step, this.error, this.broken = const [], this.previous, this.since, this.checked});

  /// Version plus récente, qu'on peut installer, et sa page de nouveautés.
  final String? version;
  final String? page;

  /// Déjà essayée sur ce serveur, puis annulée.
  final bool refused;

  /// Plus récente encore, mais elle demande un HomeSmart plus récent.
  final String? later;
  final String? step;
  final String? error;

  /// Intégrations qui ne marcheraient plus avec elle : nom et raison.
  final List<(String, String)> broken;

  /// Version d'avant, à laquelle on peut revenir, et l'heure de ses données.
  final String? previous;
  final DateTime? since;
  final DateTime? checked;

  bool get running => step != null;

  /// À proposer d'emblée : pas une version qui a déjà échoué ici.
  bool get offered => version != null && !refused && !running;

  factory HaUpdate.fromJson(Object? value) {
    final j = _map(value);
    return HaUpdate(
      version: _strOr(j['version']),
      page: _strOr(j['page']),
      refused: _bool(j['refused']),
      later: _strOr(j['later']),
      step: _strOr(j['step']),
      error: _strOr(j['error']),
      broken: [for (final b in _maps(j['broken'])) (_str(b['name']), _str(b['why']))],
      previous: _strOr(j['previous']),
      since: DateTime.tryParse(_str(j['since']))?.toLocal(),
      checked: DateTime.tryParse(_str(j['checked']))?.toLocal(),
    );
  }
}

/// État du module sur le serveur.
class HaView {
  const HaView({this.state = 'absent', this.step, this.error, this.version, this.entries = const [], this.found = const [], this.update = const HaUpdate()});

  /// absent | installing | starting | ready | failed
  final String state;
  final String? step;
  final String? error;
  final String? version;
  final List<HaEntry> entries;
  final List<HaFound> found;
  final HaUpdate update;

  HaEntry? entry(String id) => entries.where((e) => e.id == id).firstOrNull;

  factory HaView.fromJson(Object? value) {
    final j = _map(value);
    return HaView(
      state: _strOr(j['state']) ?? 'absent',
      step: _strOr(j['step']),
      error: _strOr(j['error']),
      version: _strOr(j['version']),
      entries: [for (final e in _maps(j['entries'])) HaEntry.fromJson(e)],
      found: [for (final f in _maps(j['found'])) HaFound(key: _str(f['key']), name: _str(f['name']), host: _str(f['host']), integration: _str(f['integration']))],
      update: HaUpdate.fromJson(j['update']),
    );
  }
}

/// Une intégration du catalogue.
class HaIntegration {
  const HaIntegration({required this.domain, required this.name, this.brand = '', this.local, this.browser = false, this.native, this.radio});
  final String domain;
  final String name;
  final String brand;
  final bool? local;
  final bool browser;
  final String? native;
  final String? radio;

  /// Ce qu'il faut savoir avant de l'ajouter.
  String get note {
    if (native != null) {
      return 'HomeSmart le fait déjà lui-même : $native';
    }
    if (browser) {
      return 'Connexion par la page web du fabricant : pas possible ici';
    }
    if (radio != null) {
      return 'Demande un matériel radio (${radio!}) sur le serveur';
    }
    return switch (local) {
      true => 'En local, sans Internet',
      false => 'Passe par Internet, chez le fabricant',
      null => '',
    };
  }

  static List<HaIntegration> list(Object? v) => [
        for (final j in _maps(v))
          HaIntegration(
            domain: _str(j['domain']),
            name: _str(j['name']),
            brand: _str(j['brand']),
            local: j['local'] is bool ? j['local'] as bool : null,
            browser: _bool(j['browser']),
            native: _strOr(j['native']),
            radio: _strOr(j['radio']),
          ),
      ];
}

/// Sans accents ni majuscules, pour la recherche.
String plain(String s) {
  const from = 'àâäéèêëîïôöùûüç';
  const to = 'aaaeeeeiioouuuc';
  return s.toLowerCase().split('').map((c) => from.contains(c) ? to[from.indexOf(c)] : c).join();
}

/// Les intégrations qui répondent à la recherche, les plus proches d'abord.
List<HaIntegration> search(List<HaIntegration> all, String query) {
  final q = plain(query.trim());
  final hits = <(int, HaIntegration)>[];
  for (final i in all) {
    final name = plain(i.name);
    final brand = plain(i.brand);
    final rank = name == q
        ? 0
        : name.startsWith(q)
            ? 1
            : brand.startsWith(q)
                ? 2
                : name.contains(q) || brand.contains(q) || i.domain.contains(q)
                    ? 3
                    : -1;
    if (rank >= 0) {
      hits.add((rank, i));
    }
  }
  hits.sort((a, b) => a.$1 != b.$1 ? a.$1.compareTo(b.$1) : a.$2.name.toLowerCase().compareTo(b.$2.name.toLowerCase()));
  return [for (final h in hits) h.$2];
}

/// Champ d'un formulaire d'intégration.
class HaField {
  const HaField({required this.key, required this.label, required this.kind, this.help = '', this.required = false, this.value, this.options = const [], this.custom = false, this.min, this.max, this.step, this.unit, this.slider = false, this.secret = false, this.long = false, this.open = false, this.fields = const []});
  final String key;
  final String label;
  final String kind;
  final String help;
  final bool required;
  final Object? value;
  final List<HaOption> options;
  final bool custom;
  final double? min;
  final double? max;
  final double? step;
  final String? unit;
  final bool slider;
  final bool secret;
  final bool long;
  final bool open;
  final List<HaField> fields;

  factory HaField.fromJson(Map<String, Object?> j) => HaField(
        key: _str(j['key']),
        label: _str(j['label']),
        kind: _str(j['kind']),
        help: _str(j['help']),
        required: _bool(j['required']),
        value: j['value'],
        options: HaOption.list(j['options']),
        custom: _bool(j['custom']),
        min: _num(j['min']),
        max: _num(j['max']),
        step: _num(j['step']),
        unit: _strOr(j['unit']),
        slider: _bool(j['slider']),
        secret: _bool(j['secret']),
        long: _bool(j['long']),
        open: _bool(j['open']),
        fields: list(j['fields']),
      );

  static List<HaField> list(Object? v) => [for (final f in _maps(v)) HaField.fromJson(f)];

  /// Réponses proposées au départ : valeurs par défaut des champs.
  static Map<String, Object?> initial(List<HaField> fields) => {
        for (final f in fields)
          if (f.kind == 'section') f.key: initial(f.fields) else if (f.kind != 'qr' && f.kind != 'unsupported' && f.value != null) f.key: f.value,
      };

  /// Premier champ obligatoire encore vide.
  static HaField? missing(List<HaField> fields, Map<String, Object?> given) {
    for (final f in fields) {
      if (f.kind == 'section') {
        final inner = missing(f.fields, _map(given[f.key]));
        if (inner != null) {
          return inner;
        }
      } else if (f.required && !const ['qr', 'constant', 'bool', 'unsupported'].contains(f.kind) && shown(given[f.key]).trim().isEmpty) {
        return f;
      }
    }
    return null;
  }
}

/// Étape d'un formulaire d'intégration.
class HaForm {
  const HaForm({required this.flow, required this.integration, required this.kind, required this.title, required this.text, required this.fields, required this.options, required this.errors, this.url, this.entry});
  final String flow;
  final String integration;

  /// form | menu | progress | external | done | abort
  final String kind;
  final String title;
  final String text;
  final List<HaField> fields;
  final List<HaOption> options;
  final Map<String, String> errors;
  final String? url;
  final String? entry;

  bool get over => kind == 'done' || kind == 'abort';

  factory HaForm.fromJson(Object? value) {
    final j = _map(value);
    return HaForm(
      flow: _str(j['flow']),
      integration: _str(j['integration']),
      kind: _str(j['type']),
      title: _str(j['title']),
      text: _str(j['text']),
      fields: HaField.list(j['fields']),
      options: HaOption.list(j['options']),
      errors: {for (final e in _map(j['errors']).entries) e.key: _str(e.value)},
      url: _strOr(j['url']),
      entry: _strOr(j['entry']),
    );
  }
}

/// Action propre à une intégration (un « service » de Home Assistant).
class HaAction {
  const HaAction({required this.service, required this.name, required this.help, required this.target, required this.fields});
  final String service;
  final String name;
  final String help;
  final bool target;
  final List<HaField> fields;

  static List<HaAction> list(Object? v) => [
        for (final j in _maps(v)) HaAction(service: _str(j['service']), name: _str(j['name']), help: _str(j['help']), target: _bool(j['target']), fields: HaField.list(j['fields'])),
      ];
}
