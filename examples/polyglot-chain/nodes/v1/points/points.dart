Map<String, Object?> execute(Map<String, dynamic> input, Map<String, dynamic> ctx) {
  return {'points': (input['totalCents'] as int) ~/ 1000};
}
