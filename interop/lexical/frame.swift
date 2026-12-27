import Foundation

// JSONSerialization folds duplicate keys and accepts trailing commas. Keep the raw tokens.
let tokens = try NSRegularExpression(pattern: #"("(?:[^"\\]|\\.)*")(\s*:)?|[{}]|,\s*[\]}]|-?[0-9][0-9.eE+-]*"#)

func valid(_ data: Data) -> Bool {
    guard let source = String(data: data, encoding: .utf8),
          !data.starts(with: [0xef, 0xbb, 0xbf]), !data.contains(0),
          (try? JSONSerialization.jsonObject(with: data)) is [String: Any] else { return false }

    let text = source as NSString
    var keys = [Set<Data>]()
    for match in tokens.matches(in: source, range: NSRange(location: 0, length: text.length)) {
        let token = text.substring(with: match.range)
        switch token.first {
        case "{": keys.append([])
        case "}": keys.removeLast()
        case ",": return false
        case "\"":
            let literal = text.substring(with: match.range(at: 1))
            guard let value = try? JSONDecoder().decode(String.self, from: Data(literal.utf8)) else { return false }
            // Compare the actual decoded bytes, without Swift's Unicode normalization.
            if match.range(at: 2).location != NSNotFound,
               !keys[keys.count - 1].insert(Data(value.utf8)).inserted { return false }
        default:
            guard !token.hasPrefix("-"), let n = UInt64(token), n <= 9007199254740991 else { return false }
        }
    }
    return true
}

while let line = readLine() {
    print(Data(base64Encoded: line).map(valid) == true ? "valid" : "malformed")
}
