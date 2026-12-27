import 'dart:convert';
import 'dart:io';

// The standard decoder consumes a BOM and folds duplicate keys and -0.
bool valid(List<int> payload) {
  try {
    if (payload.length >= 3 &&
        payload[0] == 0xef &&
        payload[1] == 0xbb &&
        payload[2] == 0xbf)
      return false;
    final text = utf8.decode(payload);
    if (jsonDecode(text) is! Map) return false;
    final keys = <Set<String>>[];
    final tokens = RegExp(r'("(?:[^"\\]|\\.)*")(\s*:)?|[{}]|-?\d[\d.eE+-]*');
    for (final match in tokens.allMatches(text)) {
      final token = match[0]!;
      if (token == '{') {
        keys.add({});
      } else if (token == '}') {
        keys.removeLast();
      } else if (match[1] case final String literal) {
        final String value = jsonDecode(literal);
        if (value.runes.any((r) => r >= 0xd800 && r <= 0xdfff)) return false;
        if (match[2] != null && !keys.last.add(value)) return false;
      } else if (token.startsWith('-') ||
          int.parse(token, radix: 10) > 9007199254740991) {
        return false;
      }
    }
    return true;
  } on FormatException {
    return false;
  }
}

void main() {
  while (true) {
    final line = stdin.readLineSync();
    if (line == null) return;
    stdout.writeln(valid(base64Decode(line)) ? 'valid' : 'malformed');
  }
}
