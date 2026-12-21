Future<Map<String, Object?>> execute(Map<String, dynamic> input, Map<String, dynamic> ctx) async {
  final res = await ctx['sql']('SELECT CAST(\$1 AS TEXT) AS lang, version() AS db', [input['lang']]) as Map;
  final row = res['rows'][0];
  return {'lang': row['lang'], 'db': row['db']};
}
