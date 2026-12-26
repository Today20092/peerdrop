// Read bounded §3.2 payloads. encoding/json alone replaces lone surrogates and folds duplicate keys.
package main

import (
	"bufio"
	"bytes"
	"encoding/base64"
	"encoding/json"
	"fmt"
	"os"
	"regexp"
	"strconv"
	"unicode/utf8"
)

var (
	tokens   = regexp.MustCompile(`("(?:[^"\\]|\\.)*")(\s*:)?|[{}]|-?\d[\d.eE+-]*`)
	escapes  = regexp.MustCompile(`\\\\|\\u[dD][89abAB]..\\u[dD][c-fC-F]..`)
	unpaired = regexp.MustCompile(`\\u[dD][89a-fA-F]`)
)

func valid(data []byte) bool {
	if !utf8.Valid(data) || !json.Valid(data) || bytes.TrimSpace(data)[0] != '{' {
		return false
	}
	var stack []map[string]bool
	for _, m := range tokens.FindAllSubmatch(data, -1) {
		switch m[0][0] {
		case '{':
			stack = append(stack, make(map[string]bool))
		case '}':
			stack = stack[:len(stack)-1]
		case '"':
			// Skip escaped backslashes and complete pairs before looking for a lone half.
			if unpaired.Match(escapes.ReplaceAll(m[1], []byte(" "))) {
				return false
			}
			if m[2] != nil {
				fields := stack[len(stack)-1]
				var name string
				if json.Unmarshal(m[1], &name) != nil || fields[name] {
					return false
				}
				fields[name] = true
			}
		default:
			if _, err := strconv.ParseUint(string(m[0]), 10, 53); err != nil {
				return false
			}
		}
	}
	return true
}

func main() {
	lines := bufio.NewScanner(os.Stdin)
	lines.Buffer(nil, 4<<20)
	for lines.Scan() {
		data, err := base64.StdEncoding.DecodeString(lines.Text())
		if err == nil && valid(data) {
			fmt.Println("valid")
		} else {
			fmt.Println("malformed")
		}
	}
	if err := lines.Err(); err != nil {
		panic(err)
	}
}
