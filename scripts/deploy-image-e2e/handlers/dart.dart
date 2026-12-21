import 'package:collection/collection.dart';

Future<Map<String, Object?>> execute(Map<String, dynamic> input, Map<String, dynamic> ctx) async {
  final res = await ctx['sql']('SELECT CAST(\$1 AS TEXT) AS lang, version() AS db', [input['lang']]) as Map;
  final row = res['rows'][0];
  // A pub package from locks/dart (ADR 0042).
  final sorted = [3, 1, 2].sorted((a, b) => a - b);
  return {'lang': row['lang'], 'db': row['db'], 'package': sorted.join(',')};
}
