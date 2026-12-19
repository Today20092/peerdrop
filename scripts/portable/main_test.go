package main

import (
	"bufio"
	"net/http/httptest"
	"strings"
	"testing"
)

func TestRestrictedControl(t *testing.T) {
	s := &session{allowed: "100.64.0.1"}
	for _, c := range []struct {
		host, method, path string
		code               int
	}{
		{"100.64.0.1", "GET", "/status", 200},
		{"100.64.0.2", "GET", "/status", 403},
		{"100.64.0.2", "GET", "/grant/0", 403},
		{"100.64.0.1", "POST", "/status", 403},
		{"100.64.0.1", "GET", "/status?cmd=anything", 403},
		{"100.64.0.1", "GET", "/grant/0", 404},
		{"100.64.0.1", "GET", "/anything", 404},
	} {
		r := httptest.NewRequest(c.method, c.path, nil)
		r.RemoteAddr = c.host + ":4567"
		w := httptest.NewRecorder()
		s.ServeHTTP(w, r)
		if w.Code != c.code {
			t.Errorf("%v got %d", c, w.Code)
		}
	}
}

func TestPair(t *testing.T) {
	for _, other := range []string{"", "0.0.0.0", "127.0.0.1", "100.64.0.1", "100.128.0.1", "10.1.2.3", "example.com", "::1"} {
		if validPair("100.64.0.1", other) {
			t.Fatal("accepted", other)
		}
	}
	if !validPair("100.64.0.1", "100.127.255.254") {
		t.Fatal("refused peer")
	}
}

func TestMenu(t *testing.T) {
	oldReceiver, oldSender, oldSuite, oldSizes := receiver, sender, suite, sizes
	defer func() { receiver, sender, suite, sizes = oldReceiver, oldSender, oldSuite, oldSizes }()
	for _, c := range []struct {
		input        string
		count, total int
	}{
		{"\n\n", 1, 1}, {"\n2\n", 2, 101}, {"100.80.0.7\n3\n", 22, 2134},
	} {
		receiver, sender, suite = "100.80.0.1", "100.80.0.2", "menu"
		if err := configure(bufio.NewReader(strings.NewReader(c.input))); err != nil {
			t.Fatal(err)
		}
		total := 0
		for _, size := range sizes {
			total += size
			if hashes[size] == "" {
				t.Fatal("missing digest")
			}
		}
		if total != c.total || len(sizes) != c.count {
			t.Fatal(sizes)
		}
	}
}
