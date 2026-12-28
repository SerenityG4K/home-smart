/// Version de la machine : navigateur si l'app est compilée pour lui, téléphone sinon.
library;

export 'platform_io.dart' if (dart.library.js_interop) 'platform_web.dart';
export 'types.dart';
