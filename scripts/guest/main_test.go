package main

import (
	"bufio"
	"bytes"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestParse(t *testing.T) {
	for _, c := range []struct {
		args                []string
		mode, suite, invite string
	}{
		{[]string{"self"}, "self", "", ""},
		{[]string{"host"}, "host", "", ""},
		{[]string{"join", "a.invite"}, "join", "", "a.invite"},
		{[]string{"join", "standard"}, "join", "", "standard"},
		{[]string{"host", "standard"}, "host", "standard", ""},
		{[]string{"join", "extended", "a.invite"}, "join", "extended", "a.invite"},
	} {
		mode, s, invite, err := parse(c.args)
		if err != nil || mode != c.mode || s.name != c.suite || invite != c.invite {
			t.Errorf("parse(%q) = %q %q %q %v", c.args, mode, s.name, invite, err)
		}
	}
	for _, args := range [][]string{nil, {"join"}, {"host", "huge"}, {"join", "huge", "a"}, {"self", "standard", "x"}} {
		if _, _, _, err := parse(args); err == nil {
			t.Errorf("parse(%q) accepted", args)
		}
	}
}

func TestSuiteVolumes(t *testing.T) {
	for name, want := range map[string]int64{"standard": 101, "extended": 1391} {
		s := suites[name]
		total, largest := s.total()
		if s.name != name || total != want<<20 || largest > 1<<30 {
			t.Errorf("%s: total %d largest %d", name, total, largest)
		}
	}
}

func TestGenerateIsFixedByName(t *testing.T) {
	var a, b, other bytes.Buffer
	const size = 1<<20 + 7
	for _, c := range []struct {
		w    *bytes.Buffer
		name string
	}{{&a, "x"}, {&b, "x"}, {&other, "y"}} {
		if err := generate(c.w, c.name, size); err != nil {
			t.Fatal(err)
		}
	}
	if a.Len() != size || !bytes.Equal(a.Bytes(), b.Bytes()) || bytes.Equal(a.Bytes(), other.Bytes()) {
		t.Fatal("generated data is not fixed by its name")
	}
}

func TestProgress(t *testing.T) {
	if done, total, ok := progress("5 of 10 bytes"); !ok || done != 5 || total != 10 {
		t.Fatal(done, total, ok)
	}
	for _, line := range []string{"5 of ? bytes", "5 bytes are there already", "accepted"} {
		if _, _, ok := progress(line); ok {
			t.Errorf("accepted %q", line)
		}
	}
}

func TestReceiveChecksAndRemoves(t *testing.T) {
	s := suite{name: "test", steps: []step{{1, false}, {2, true}}}
	paused := `{"event":"received","ok":false,"reason":"paused","state":"partial"}` + "\n"
	arrived := `{"event":"received","ok":true,"state":"arrived"}` + "\n"
	write := func(dir string, i int) {
		f, err := os.Create(filepath.Join(dir, s.file(i)))
		if err != nil {
			t.Fatal(err)
		}
		defer f.Close()
		if err := generate(f, s.file(i), s.steps[i].mib<<20); err != nil {
			t.Fatal(err)
		}
	}
	read := func(events, dir string) error {
		return receive(bufio.NewReader(strings.NewReader(events)), dir, s)
	}

	one := suite{name: "test", steps: s.steps[:1]}
	dir := t.TempDir()
	write(dir, 0)
	if err := receive(bufio.NewReader(strings.NewReader(paused+arrived)), dir, one); err != nil {
		t.Fatal(err)
	}
	if left, _ := os.ReadDir(dir); len(left) != 0 {
		t.Fatal("verified file kept")
	}

	dir = t.TempDir()
	write(dir, 0)
	if read(arrived, dir) == nil {
		t.Error("accepted a suite that ended early")
	}
	if os.WriteFile(filepath.Join(dir, s.file(0)), []byte("wrong"), 0600) != nil || read(arrived, dir) == nil {
		t.Error("accepted changed data")
	}
	write(dir, 0)
	if os.WriteFile(filepath.Join(dir, "extra"), nil, 0600) != nil || read(arrived, dir) == nil {
		t.Error("accepted an extra file")
	}
}
