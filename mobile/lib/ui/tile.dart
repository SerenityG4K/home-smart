/// Tuile d'un appareil, la même que sur le bureau (`src/gui/mod.rs`) : claire quand il est allumé,
/// sombre quand il est éteint, seulement esquissée quand il ne répond pas.
library;

import 'dart:ui' show lerpDouble;

import 'package:material_ui/material_ui.dart';

import 'theme.dart';

/// Deux tuiles côte à côte sur un téléphone, davantage sur un écran large. La hauteur suit la taille
/// du texte choisie dans le système.
SliverGridDelegateWithMaxCrossAxisExtent tileGrid(BuildContext context) => SliverGridDelegateWithMaxCrossAxisExtent(
      maxCrossAxisExtent: 210,
      mainAxisExtent: 82 + MediaQuery.textScalerOf(context).scale(44),
      mainAxisSpacing: 12,
      crossAxisSpacing: 12,
    );

class DeviceTile extends StatefulWidget {
  const DeviceTile({super.key, required this.icon, required this.name, required this.state, required this.lit, required this.online, this.alert, this.onTap, this.onMore, this.moreKey});
  final IconData icon;
  final String name;
  final String state;
  final bool lit;
  final bool online;

  /// Problème en cours : bord et état de cette couleur.
  final Color? alert;

  final VoidCallback? onTap;

  /// Détails. Avec, un appui commande l'appareil et « … » ouvre ses détails (un appui long aussi) ;
  /// sans, un appui les ouvre.
  final VoidCallback? onMore;
  final Key? moreKey;

  @override
  State<DeviceTile> createState() => _DeviceTileState();
}

class _DeviceTileState extends State<DeviceTile> {
  bool _pressed = false;

  static final _shape = RoundedRectangleBorder(borderRadius: BorderRadius.circular(22));

  @override
  Widget build(BuildContext context) {
    final w = widget;
    final switches = w.onMore != null;
    return AnimatedScale(
      scale: _pressed ? 0.96 : 1,
      duration: Duration(milliseconds: _pressed ? 90 : 220),
      curve: Curves.easeOutCubic,
      child: TweenAnimationBuilder<double>(
        tween: Tween(end: w.lit && w.online ? 1 : 0),
        duration: const Duration(milliseconds: 260),
        curve: Curves.easeOutCubic,
        builder: (context, t, _) {
          final faded = w.online ? 1.0 : 0.6;
          final ink = Color.lerp(Palette.text, Palette.tileInk, t)!.withValues(alpha: faded);
          final ink2 = !w.online ? Palette.off : Color.lerp(Palette.muted, Palette.tileInk2, t)!;
          return Material(
            color: w.online ? Color.lerp(Palette.surface, Palette.tileOn, t) : Colors.transparent,
            shape: _shape.copyWith(
              side: w.alert != null
                  ? BorderSide(color: w.alert!, width: 2)
                  : BorderSide(color: Palette.line.withValues(alpha: 1 - t), width: w.online ? 1 : 1.5),
            ),
            child: Stack(children: [
              Positioned.fill(
                child: Semantics(
                  button: true,
                  toggled: switches && w.online ? w.lit : null,
                  label: '${w.name}, ${w.state}',
                  excludeSemantics: true,
                  onTap: w.onTap,
                  onLongPress: w.onMore,
                  // L'encre suit la forme elle-même : pas de découpe arrondie à chaque dessin de la tuile.
                  child: InkWell(
                    customBorder: _shape,
                    onTap: w.onTap,
                    onLongPress: w.onMore,
                    onHighlightChanged: (v) => setState(() => _pressed = v),
                    child: Padding(
                      padding: const EdgeInsets.fromLTRB(14, 14, 14, 13),
                      child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                        Bubble(icon: w.icon, lit: t, faded: faded),
                        const Spacer(),
                        Text(w.name, maxLines: 1, overflow: TextOverflow.ellipsis, style: TextStyle(color: ink, fontSize: 15, fontWeight: FontWeight.w700, height: 1.25)),
                        Text(w.state, maxLines: 1, overflow: TextOverflow.ellipsis, style: TextStyle(color: w.alert != null && t < 0.5 ? w.alert : ink2, fontSize: 13, height: 1.35)),
                      ]),
                    ),
                  ),
                ),
              ),
              Positioned(
                right: 2,
                top: 2,
                width: 48,
                height: 48,
                child: switches
                    ? IconButton(key: w.moreKey, tooltip: 'Détails de ${w.name}', visualDensity: VisualDensity.standard, onPressed: w.onMore, icon: Icon(Icons.more_horiz_rounded, size: 20, color: ink2))
                    : IgnorePointer(child: ExcludeSemantics(child: Icon(Icons.chevron_right_rounded, size: 20, color: ink2.withValues(alpha: 0.7)))),
              ),
            ]),
          );
        },
      ),
    );
  }
}

/// Pastille ronde de l'icône ; `lit` va de 0 (éteint) à 1 (allumé, soleil).
class Bubble extends StatelessWidget {
  const Bubble({super.key, required this.icon, required this.lit, this.faded = 1, this.size = 42});
  final IconData icon;
  final double lit;
  final double faded;
  final double size;

  @override
  Widget build(BuildContext context) => Container(
        width: size,
        height: size,
        decoration: BoxDecoration(shape: BoxShape.circle, color: Color.lerp(Palette.raised, Palette.sun, lit)!.withValues(alpha: faded)),
        child: Icon(icon, size: size * 0.52, color: Color.lerp(Palette.muted, Palette.sunInk, lit)!.withValues(alpha: faded)),
      );
}

/// Grand interrupteur à deux positions, « Éteint » et « Allumé » : la pastille glisse de l'une à
/// l'autre et prend la couleur soleil.
class PowerSwitch extends StatelessWidget {
  const PowerSwitch({super.key, required this.on, required this.onChanged});
  final bool on;

  /// `null` : l'appareil ne répond pas.
  final ValueChanged<bool>? onChanged;

  @override
  Widget build(BuildContext context) => TweenAnimationBuilder<double>(
        tween: Tween(end: on ? 1 : 0),
        duration: const Duration(milliseconds: 260),
        curve: Curves.easeOutCubic,
        builder: (context, t, _) => Semantics(
          toggled: on,
          label: on ? 'Allumé' : 'Éteint',
          excludeSemantics: true,
          onTap: onChanged == null ? null : () => onChanged!(!on),
          child: Container(
            height: 60,
            padding: const EdgeInsets.all(4),
            decoration: BoxDecoration(color: Palette.raised, borderRadius: BorderRadius.circular(18)),
            child: Stack(fit: StackFit.expand, children: [
              Align(
                alignment: Alignment(lerpDouble(-1, 1, t)!, 0),
                child: FractionallySizedBox(
                  widthFactor: 0.5,
                  heightFactor: 1,
                  child: DecoratedBox(decoration: BoxDecoration(color: Color.lerp(Palette.raisedHi, Palette.sun, t)!.withValues(alpha: onChanged == null ? 0.4 : 1), borderRadius: BorderRadius.circular(14))),
                ),
              ),
              Row(children: [
                for (final (label, value) in const [('Éteint', false), ('Allumé', true)])
                  Expanded(
                    child: GestureDetector(
                      behavior: HitTestBehavior.opaque,
                      onTap: onChanged == null || value == on ? null : () => onChanged!(value),
                      child: Center(
                        child: Text(
                          label,
                          style: TextStyle(
                            fontSize: 16,
                            fontWeight: FontWeight.w700,
                            color: onChanged == null ? Palette.faint : value ? Color.lerp(Palette.muted, Palette.sunInk, t) : Color.lerp(Palette.text, Palette.muted, t),
                          ),
                        ),
                      ),
                    ),
                  ),
              ]),
            ]),
          ),
        ),
      );
}

/// Grille grise qui respire, le temps de la première lecture : la page a déjà sa forme.
class TilesLoading extends StatefulWidget {
  const TilesLoading({super.key});

  @override
  State<TilesLoading> createState() => _TilesLoadingState();
}

class _TilesLoadingState extends State<TilesLoading> with SingleTickerProviderStateMixin {
  late final _breath = AnimationController(vsync: this, duration: const Duration(milliseconds: 900))..repeat(reverse: true);

  @override
  void dispose() {
    _breath.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => Semantics(
        label: 'Lecture des appareils…',
        child: FadeTransition(
          opacity: Tween(begin: 0.45, end: 1.0).animate(CurvedAnimation(parent: _breath, curve: Curves.easeInOut)),
          child: GridView.builder(
            physics: const NeverScrollableScrollPhysics(),
            padding: const EdgeInsets.fromLTRB(16, 96, 16, 16),
            gridDelegate: tileGrid(context),
            itemCount: 6,
            itemBuilder: (_, _) => DecoratedBox(decoration: BoxDecoration(color: Palette.surface, borderRadius: BorderRadius.circular(22))),
          ),
        ),
      );
}
