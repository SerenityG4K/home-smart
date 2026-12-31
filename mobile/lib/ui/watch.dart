/// Redessin limité : `builder` n'est rappelé que si ce que `select` lit a changé, et jamais tant que
/// l'écran est caché (autre onglet, page ouverte par-dessus) : il se met à jour en revenant. Le
/// client prévient à chaque nouvelle ; sans cela, toute l'app se redessinerait pour une mesure.
library;

import 'package:material_ui/material_ui.dart';

class Watch<T> extends StatefulWidget {
  const Watch(this.source, {super.key, required this.select, required this.builder});
  final Listenable source;

  /// Ce que l'écran affiche. Plusieurs valeurs : un enregistrement `(a, b)`, comparé champ par champ.
  final T Function() select;
  final Widget Function(BuildContext context, T value) builder;

  @override
  State<Watch<T>> createState() => _WatchState<T>();
}

class _WatchState<T> extends State<Watch<T>> {
  late T _value;

  /// Dernier dessin, rendu tel quel tant qu'il est à jour (Flutter n'y touche alors pas).
  Widget? _drawn;
  bool _visible = true;

  @override
  void initState() {
    super.initState();
    widget.source.addListener(_changed);
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    // Flutter arrête les animations des écrans cachés : c'est ce signal qui dit si on est vu.
    final visible = TickerMode.valuesOf(context).enabled;
    if (visible == _visible) {
      _drawn = null;
    }
    _visible = visible;
  }

  @override
  void didUpdateWidget(Watch<T> old) {
    super.didUpdateWidget(old);
    _drawn = null;
    if (old.source != widget.source) {
      old.source.removeListener(_changed);
      widget.source.addListener(_changed);
    }
  }

  @override
  void dispose() {
    widget.source.removeListener(_changed);
    super.dispose();
  }

  void _changed() {
    if (mounted && _visible && widget.select() != _value) {
      setState(() {});
    }
  }

  @override
  Widget build(BuildContext context) {
    final drawn = _drawn;
    if (drawn != null && (!_visible || widget.select() == _value)) {
      return drawn;
    }
    return _drawn = widget.builder(context, _value = widget.select());
  }
}
