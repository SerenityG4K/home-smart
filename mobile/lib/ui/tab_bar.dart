/// Barre des onglets : en bas sur un téléphone, à gauche sur un grand écran. Celle de Material
/// compte une centaine d'éléments par onglet et les repeint tous à chaque image de son animation
/// (et de son onde) : près de 2 800 par changement d'onglet, plus que la page qui arrive.
library;

import 'package:material_ui/material_ui.dart';

import 'theme.dart';

class TabItem {
  const TabItem({required this.key, required this.icon, required this.selectedIcon, required this.label, this.badge});
  final Key key;
  final IconData icon;
  final IconData selectedIcon;
  final String label;

  /// Pastille de l'icône (alertes non lues), qui suit seule ce qu'elle compte.
  final Widget Function(Widget icon)? badge;
}

class HomeTabs extends StatelessWidget {
  const HomeTabs({super.key, required this.items, required this.selected, required this.onSelected, this.vertical = false});
  final List<TabItem> items;
  final int selected;
  final ValueChanged<int> onSelected;
  final bool vertical;

  @override
  Widget build(BuildContext context) {
    final tabs = [
      for (final (i, item) in items.indexed)
        _Tab(key: item.key, item: item, selected: i == selected, position: 'Onglet ${i + 1} sur ${items.length}', onTap: () => onSelected(i)),
    ];
    // Une très grande écriture reste entière dans la barre.
    return MediaQuery.withClampedTextScaling(
      maxScaleFactor: 1.3,
      // Un seul calque pour toute la barre : chacun est reparcouru à chaque image de l'écran.
      child: RepaintBoundary(
        child: Material(
          color: Palette.nav,
          child: vertical
              ? SafeArea(right: false, child: SizedBox(width: 92, child: SingleChildScrollView(padding: const EdgeInsets.symmetric(vertical: 10), child: Column(children: [for (final t in tabs) SizedBox(height: 72, child: t)]))))
              : SafeArea(top: false, child: SizedBox(height: 68, child: Row(children: [for (final t in tabs) Expanded(child: t)]))),
        ),
      ),
    );
  }
}

class _Tab extends StatefulWidget {
  const _Tab({super.key, required this.item, required this.selected, required this.position, required this.onTap});
  final TabItem item;
  final bool selected;

  /// « Onglet 2 sur 4 », lu par les lecteurs d'écran.
  final String position;
  final VoidCallback onTap;

  @override
  State<_Tab> createState() => _TabState();
}

class _TabState extends State<_Tab> with SingleTickerProviderStateMixin {
  late final _c = AnimationController(vsync: this, duration: const Duration(milliseconds: 220), value: widget.selected ? 1 : 0);
  late final _grow = CurvedAnimation(parent: _c, curve: Curves.easeOutCubic, reverseCurve: Curves.easeInCubic);

  @override
  void didUpdateWidget(_Tab old) {
    super.didUpdateWidget(old);
    if (old.selected != widget.selected) {
      final to = widget.selected ? 1.0 : 0.0;
      if (MediaQuery.disableAnimationsOf(context)) {
        _c.value = to;
      } else {
        _c.animateTo(to);
      }
    }
  }

  @override
  void dispose() {
    _grow.dispose();
    _c.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final (item, on) = (widget.item, widget.selected);
    final color = on ? Palette.accent : Palette.muted;
    final icon = Icon(on ? item.selectedIcon : item.icon, color: color, size: 24);
    return Semantics(
      container: true,
      button: true,
      selected: on,
      hint: widget.position,
      child: InkWell(
        onTap: widget.onTap,
        borderRadius: BorderRadius.circular(18),
        // La pastille répond déjà au doigt : pas d'onde par-dessus.
        splashFactory: NoSplash.splashFactory,
        child: Column(mainAxisAlignment: MainAxisAlignment.center, children: [
          CustomPaint(
            painter: _Pill(_grow),
            child: SizedBox(width: 64, height: 32, child: Center(child: item.badge?.call(icon) ?? icon)),
          ),
          const SizedBox(height: 4),
          Text(item.label, maxLines: 1, overflow: TextOverflow.ellipsis, style: TextStyle(fontSize: 12, height: 1.3, color: color, fontWeight: on ? FontWeight.w600 : FontWeight.w400)),
        ]),
      ),
    );
  }
}

/// Pastille de l'onglet choisi : s'ouvre depuis son centre.
class _Pill extends CustomPainter {
  _Pill(this.grow) : super(repaint: grow);
  final Animation<double> grow;

  @override
  void paint(Canvas canvas, Size size) {
    final t = grow.value;
    if (t > 0) {
      final r = Rect.fromCenter(center: size.center(Offset.zero), width: size.width * (0.45 + 0.55 * t), height: size.height);
      canvas.drawRRect(RRect.fromRectAndRadius(r, const Radius.circular(16)), Paint()..color = Palette.accent.withValues(alpha: 0.18 * t));
    }
  }

  @override
  bool shouldRepaint(_Pill old) => old.grow != grow;
}
