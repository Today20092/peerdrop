// Fixed synthetic PeerDrop checks. No HTTP control listener or remote commands.
package main

import (
	"bufio"
	"bytes"
	"context"
	"crypto/aes"
	"crypto/cipher"
	"crypto/sha256"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"os/signal"
	"path/filepath"
	"runtime"
	"strconv"
	"strings"
	"syscall"
	"time"
)

const sampleHash = "a4f60230a68cc7015c372bb8f667c3fa529d380556bbabcfa16a32fbc13e566f"

var binaryHash string

func matches(path, expected string) bool {
	info, err := os.Lstat(path)
	if err != nil || !info.Mode().IsRegular() {
		return false
	}
	f, err := os.Open(path)
	if err != nil {
		return false
	}
	defer f.Close()
	h := sha256.New()
	_, err = io.Copy(h, f)
	return err == nil && fmt.Sprintf("%x", h.Sum(nil)) == expected
}

type kit struct {
	ctx      context.Context
	cli, dir string
	local    bool
}

func (k kit) command(home string, args ...string) *exec.Cmd {
	c := exec.CommandContext(k.ctx, k.cli, args...)
	c.Dir = k.dir
	c.Env = append(os.Environ(), "PEERDROP_HOME="+filepath.Join(k.dir, home))
	return c
}

func route(path map[string]json.RawMessage) string {
	_, direct := path["direct"]
	_, relay := path["relay"]
	switch {
	case direct && relay:
		return "mixed"
	case direct:
		return "direct"
	case relay:
		return "relay"
	default:
		return "unknown"
	}
}

func (k kit) send(invite string) error {
	info, err := os.Lstat(invite)
	if err != nil || !info.Mode().IsRegular() || info.Size() > 65536 || info.Size() == 0 {
		return errors.New("Choose the invitation file from your host.")
	}
	sample := filepath.Join(filepath.Dir(k.cli), "sample.bin")
	if !matches(sample, sampleHash) {
		return errors.New("Missing or damaged test sample.")
	}
	// Copy only the verified, fixed sample into the isolated sending directory.
	data, err := os.ReadFile(sample)
	if err != nil || fmt.Sprintf("%x", sha256.Sum256(data)) != sampleHash || os.WriteFile(filepath.Join(k.dir, "sample.bin"), data, 0600) != nil {
		return errors.New("Cannot prepare test sample.")
	}
	args := []string{"send", "sample.bin", "--to", invite, "--timeout", "2m"}
	if k.local {
		args = append(args, "--local", "--route-policy", "direct_only")
	}
	start := time.Now()
	out, err := k.command("guest", args...).Output()
	var result struct {
		OK    bool
		State string
		Path  map[string]json.RawMessage
	}
	if err != nil || json.Unmarshal(out, &result) != nil || !result.OK || result.State != "arrived" {
		return errors.New("No delivery receipt. Check connectivity and request a fresh invitation.")
	}
	fmt.Printf("Receipt confirmed | %s/%s | 1 MiB | %d ms | final path %s\n", runtime.GOOS, runtime.GOARCH, time.Since(start).Milliseconds(), route(result.Path))
	return nil
}

func (k kit) host(invite string, self bool) error {
	args := []string{"serve", "--once", "--timeout", "10m"}
	if k.local {
		args = append(args, "--local", "--route-policy", "direct_only")
	}
	server := k.command("host", args...)
	out, err := server.StdoutPipe()
	if err != nil || server.Start() != nil {
		return errors.New("Could not start PeerDrop.")
	}
	defer func() {
		if server.ProcessState == nil {
			server.Process.Kill()
			server.Wait()
		}
	}()
	events := bufio.NewReader(out)
	line, err := events.ReadBytes('\n')
	var event struct{ Event string }
	if err != nil || json.Unmarshal(line, &event) != nil || event.Event != "ready" {
		return errors.New("Receiver did not start.")
	}
	if k.command("host", "token", "create", "--into", "inbox", "--link-file", invite, "--expires", "10m", "--uses", "1", "--first-peer", "--max-total-bytes", "1048576").Run() != nil {
		return errors.New("Cannot create invitation. Use a new file name in a writable folder.")
	}
	// The CLI creates the private file exclusively. Never read or print its contents.
	if !self {
		fmt.Println("Privately send this invitation file to one tester. Keep this window open for up to 10 minutes.\n" + invite)
	}
	if self {
		if err := k.send(invite); err != nil {
			return err
		}
	}
	_, err = io.Copy(io.Discard, events)
	if server.Wait() != nil || err != nil {
		return errors.New("Receiver stopped or timed out.")
	}
	inbox := filepath.Join(k.dir, "inbox")
	entries, err := os.ReadDir(inbox)
	if err != nil || len(entries) != 1 || entries[0].Name() != "sample.bin" || !matches(filepath.Join(inbox, "sample.bin"), sampleHash) {
		return errors.New("Expected sample did not arrive intact.")
	}
	fmt.Println("PASS | verified 1 MiB by SHA-256")
	return nil
}

// A transfer of an opt-in suite. Sizes are MiB. A paused one is stopped partway and resumed.
type step struct {
	mib    int64
	paused bool
}

type suite struct {
	name    string
	steps   []step
	session time.Duration // whole host or join run, and the life of the invitation
	send    string        // limit for each send or retry
}

var suites = map[string]suite{
	"standard": {"standard", []step{{1, false}, {100, false}}, 30 * time.Minute, "20m"},
	"extended": {"extended", []step{{1, false}, {10, false}, {100, false}, {1024, false}, {256, true}}, 2 * time.Hour, "1h"},
}

func (s suite) file(i int) string {
	return fmt.Sprintf("%s-%d-%dMiB.bin", s.name, i+1, s.steps[i].mib)
}

// total and largest are in bytes.
func (s suite) total() (total, largest int64) {
	for _, step := range s.steps {
		total += step.mib << 20
		largest = max(largest, step.mib<<20)
	}
	return total, largest
}

// generate writes size bytes that depend only on name: an AES-CTR keystream,
// so neither side needs a stored copy and compression cannot shorten it.
func generate(w io.Writer, name string, size int64) error {
	key := sha256.Sum256([]byte("peerdrop-check:" + name))
	block, err := aes.NewCipher(key[:])
	if err != nil {
		return err
	}
	stream := cipher.NewCTR(block, make([]byte, aes.BlockSize))
	buf := make([]byte, 1<<20)
	for size > 0 {
		chunk := buf[:min(size, int64(len(buf)))]
		clear(chunk)
		stream.XORKeyStream(chunk, chunk)
		if _, err := w.Write(chunk); err != nil {
			return err
		}
		size -= int64(len(chunk))
	}
	return nil
}

func expected(name string, size int64) (string, error) {
	h := sha256.New()
	err := generate(h, name, size)
	return fmt.Sprintf("%x", h.Sum(nil)), err
}

type reply struct {
	OK      bool
	Event   string
	State   string
	Reason  string
	Paused  bool
	Resumed int64 `json:"resumed_bytes"`
	Path    map[string]json.RawMessage
}

// reply runs one CLI command and reads its JSON, also when it exits with a failure code.
func (k kit) reply(args ...string) (reply, error) {
	out, _ := k.command("guest", args...).Output()
	var r reply
	err := json.Unmarshal(out, &r)
	return r, err
}

// progress reads the "DONE of TOTAL bytes" line that --progress prints.
func progress(line string) (done, total int64, ok bool) {
	fields := strings.Fields(line)
	if len(fields) != 4 || fields[1] != "of" || fields[3] != "bytes" {
		return 0, 0, false
	}
	done, e1 := strconv.ParseInt(fields[0], 10, 64)
	total, e2 := strconv.ParseInt(fields[2], 10, 64)
	return done, total, e1 == nil && e2 == nil
}

// pauseAndRetry starts a slowed send, pauses it partway and resumes the same delivery.
func (k kit) pauseAndRetry(args []string, limit string) (reply, error) {
	const id = "pause-check"
	send := k.command("guest", append(args, "--id", id, "--max-rate", "4M", "--progress")...)
	var out bytes.Buffer
	send.Stdout = &out
	log, err := send.StderrPipe()
	if err != nil || send.Start() != nil {
		return reply{}, errors.New("Could not start PeerDrop.")
	}
	paused := false
	// Drain stderr to the end. Its lines can hold addresses, so none is shown.
	lines := bufio.NewScanner(log)
	for lines.Scan() {
		done, total, ok := progress(lines.Text())
		if ok && !paused && done >= 4<<20 && done < total {
			r, err := k.reply("pause", id)
			paused = err == nil && r.OK && r.Paused
		}
	}
	_, _ = io.Copy(io.Discard, log)
	_ = send.Wait()
	var first reply
	if !paused || json.Unmarshal(out.Bytes(), &first) != nil || first.Reason != "paused" {
		return reply{}, errors.New("Could not pause the transfer partway.")
	}
	fmt.Println("Paused partway. Resuming the same transfer.")
	r, err := k.reply("retry", id, "--timeout", limit)
	if err != nil || r.Resumed <= 0 || r.Resumed >= 256<<20 {
		return reply{}, errors.New("The retry did not resume from the partial file.")
	}
	return r, nil
}

func (k kit) sendSuite(invite string, s suite) error {
	info, err := os.Lstat(invite)
	if err != nil || !info.Mode().IsRegular() || info.Size() > 65536 || info.Size() == 0 {
		return errors.New("Choose the invitation file from your host.")
	}
	for i, step := range s.steps {
		name, size := s.file(i), step.mib<<20
		path := filepath.Join(k.dir, name)
		f, err := os.OpenFile(path, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0600)
		if err == nil {
			err = errors.Join(generate(f, name, size), f.Close())
		}
		if err != nil {
			return errors.New("Cannot prepare test data. Check free temporary space.")
		}
		args := []string{"send", name, "--to", invite, "--timeout", s.send}
		if k.local {
			args = append(args, "--local", "--route-policy", "direct_only")
		}
		start := time.Now()
		var r reply
		if step.paused {
			r, err = k.pauseAndRetry(args, s.send)
		} else {
			r, err = k.reply(args...)
		}
		elapsed := time.Since(start).Milliseconds()
		if err != nil || !r.OK || r.State != "arrived" {
			if step.paused && err != nil && k.ctx.Err() == nil {
				return err
			}
			return errors.New("No delivery receipt. Check connectivity and request a fresh invitation.")
		}
		note := ""
		if step.paused {
			note = fmt.Sprintf(" | paused and resumed with %d bytes kept", r.Resumed)
		}
		fmt.Printf("Receipt confirmed | %s/%s | %s %d/%d | %d MiB | %d ms | final path %s%s\n", runtime.GOOS, runtime.GOARCH, s.name, i+1, len(s.steps), step.mib, elapsed, route(r.Path), note)
		if os.Remove(path) != nil {
			return errors.New("Cannot remove test data.")
		}
	}
	return nil
}

// receive checks each saved file as the receiver reports it, then removes it.
func receive(events *bufio.Reader, inbox string, s suite) error {
	for i := 0; i < len(s.steps); {
		line, err := events.ReadBytes('\n')
		var r reply
		if err != nil || json.Unmarshal(line, &r) != nil || r.Event == "stopped" {
			return errors.New("Receiver stopped or timed out.")
		}
		// A pause reports a partial receipt; the retry reports the arrival.
		if r.Event != "received" || r.State != "arrived" {
			continue
		}
		name, size := s.file(i), s.steps[i].mib<<20
		path := filepath.Join(inbox, name)
		hash, err := expected(name, size)
		if err != nil || !matches(path, hash) {
			return errors.New("Expected file did not arrive intact. Both sides must choose the same suite.")
		}
		entries, err := os.ReadDir(inbox)
		if err != nil {
			return errors.New("Cannot inspect received files.")
		}
		for _, entry := range entries {
			if i == len(s.steps)-1 && entry.Name() != name {
				return errors.New("Unexpected file received.")
			}
		}
		if os.Remove(path) != nil {
			return errors.New("Cannot remove received test data.")
		}
		fmt.Printf("Verified %s %d/%d | %d MiB by SHA-256\n", s.name, i+1, len(s.steps), s.steps[i].mib)
		i++
	}
	return nil
}

func (k kit) hostSuite(invite string, s suite, self bool) error {
	total, largest := s.total()
	limit := fmt.Sprintf("%dm", s.session/time.Minute)
	args := []string{"serve", "--timeout", limit, "--max-bytes", strconv.FormatInt(largest, 10)}
	if k.local {
		args = append(args, "--local", "--route-policy", "direct_only")
	}
	server := k.command("host", args...)
	out, err := server.StdoutPipe()
	if err != nil || server.Start() != nil {
		return errors.New("Could not start PeerDrop.")
	}
	defer func() {
		server.Process.Kill()
		server.Wait()
	}()
	events := bufio.NewReader(out)
	line, err := events.ReadBytes('\n')
	var event struct{ Event string }
	if err != nil || json.Unmarshal(line, &event) != nil || event.Event != "ready" {
		return errors.New("Receiver did not start.")
	}
	// One transfer for each step, their exact total size, and no longer than the session.
	if k.command("host", "token", "create", "--into", "inbox", "--link-file", invite, "--expires", limit, "--uses", strconv.Itoa(len(s.steps)), "--max-total-bytes", strconv.FormatInt(total, 10)).Run() != nil {
		return errors.New("Cannot create invitation. Use a new file name in a writable folder.")
	}
	sent := make(chan error, 1)
	if self {
		go func() {
			err := k.sendSuite(invite, s)
			if err != nil {
				server.Process.Kill()
			}
			sent <- err
		}()
	} else {
		fmt.Printf("Privately send this invitation file to one tester, who must choose the %s suite (%d MiB). Keep this window open for up to %s.\n%s\n", s.name, total>>20, limit, invite)
	}
	err = receive(events, filepath.Join(k.dir, "inbox"), s)
	if self {
		if err != nil {
			server.Process.Kill()
		}
		if sendErr := <-sent; sendErr != nil {
			return sendErr
		}
	}
	if err != nil {
		return err
	}
	if !self {
		// The last receipt must reach the sender before the receiver stops.
		select {
		case <-time.After(15 * time.Second):
		case <-k.ctx.Done():
		}
	}
	fmt.Printf("PASS | %s suite | %d files | %d MiB verified by SHA-256\n", s.name, len(s.steps), total>>20)
	return nil
}

// parse reads "self|host [suite]" and "join [suite] <invitation file>". No suite means quick.
func parse(args []string) (mode string, s suite, invite string, err error) {
	usage := errors.New("Use self [suite], host [suite] or join [suite] <invitation file>. Suites: standard, extended.")
	if len(args) == 0 {
		return "", s, "", usage
	}
	mode, rest := args[0], args[1:]
	switch mode {
	case "self", "host":
	case "join":
		if len(rest) == 0 {
			return "", s, "", usage
		}
		invite, rest = rest[len(rest)-1], rest[:len(rest)-1]
	default:
		return "", s, "", usage
	}
	if len(rest) > 1 {
		return "", s, "", usage
	}
	if len(rest) == 1 {
		var ok bool
		if s, ok = suites[rest[0]]; !ok {
			return "", s, "", usage
		}
	}
	return mode, s, invite, nil
}

func run(args []string) error {
	mode, s, link, err := parse(args)
	if err != nil {
		return err
	}
	exe, err := os.Executable()
	if err != nil {
		return errors.New("Cannot locate kit.")
	}
	cli := filepath.Join(filepath.Dir(exe), "runtime", "peerdrop.exe")
	if !matches(cli, binaryHash) {
		return errors.New("Extract the complete kit. PeerDrop is missing or damaged.")
	}
	dir, err := os.MkdirTemp("", "peerdrop-check-")
	if err != nil {
		return errors.New("Temporary storage unavailable.")
	}
	defer os.RemoveAll(dir)
	stop, cancel := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM, syscall.SIGHUP)
	defer cancel()
	limit := 10 * time.Minute
	if s.name != "" {
		limit = s.session
	}
	ctx, expire := context.WithTimeout(stop, limit)
	defer expire()
	k := kit{ctx, cli, dir, false}
	if k.command("preflight", "--version").Run() != nil {
		if runtime.GOOS == "linux" {
			return errors.New("PeerDrop could not start. Check executable permissions and glibc 2.35 or newer.")
		}
		return errors.New("PeerDrop could not start. Check the kit architecture and OS permissions.")
	}
	invite := filepath.Join(dir, "PeerDrop.invite")
	switch mode {
	case "self":
		fmt.Println("Checking two peers on this computer. This does not measure internet speed.")
		k.local = true
		if s.name != "" {
			return k.hostSuite(invite, s, true)
		}
		return k.host(invite, true)
	case "host":
		if s.name != "" {
			return k.hostSuite(invite, s, false)
		}
		return k.host(invite, false)
	}
	path, err := filepath.Abs(link)
	if err != nil {
		return errors.New("Choose the invitation file from your host.")
	}
	if s.name != "" {
		return k.sendSuite(path, s)
	}
	return k.send(path)
}

func droppedFile(input string) string {
	path := strings.Trim(strings.TrimSpace(input), "\"'")
	if runtime.GOOS != "windows" {
		path = strings.NewReplacer(`\ `, " ", `\(`, "(", `\)`, ")").Replace(path)
	}
	return path
}

func main() {
	args := os.Args[1:]
	input := bufio.NewReader(os.Stdin)
	interactive := len(args) == 0
	if interactive {
		fmt.Println("PeerDrop check  /  No account needed\n1  Test this computer\n2  Join a test and send 1 MiB of generated data\n3  Host one test for 10 minutes\n4  Larger benchmark: Standard (101 MiB) or Extended (1.4 GiB, with pause and resume)\nJoining and hosting use internet discovery and may use a relay.")
		fmt.Print("Select [1] or drop an invitation file here and press Enter: ")
		choice, err := input.ReadString('\n')
		if err != nil {
			os.Exit(1)
		}
		choice = strings.TrimSpace(choice)
		switch choice {
		case "1", "":
			args = []string{"self"}
		case "3":
			args = []string{"host"}
		case "4":
			ask := func(question string) string {
				fmt.Print(question)
				value, _ := input.ReadString('\n')
				return strings.TrimSpace(value)
			}
			mode := ask("host or join? ")
			name := ask("standard or extended (both sides must match)? ")
			args = []string{mode, name}
			if _, ok := suites[name]; !ok {
				args = nil
			} else if mode == "join" {
				args = append(args, droppedFile(ask("Invitation file path: ")))
			}
		default:
			if choice == "2" {
				fmt.Print("Invitation file path: ")
				choice, _ = input.ReadString('\n')
			}
			args = []string{"join", droppedFile(choice)}
		}
	}
	err := run(args)
	if err != nil {
		fmt.Println("Stopped.", err)
	}
	if interactive {
		fmt.Print("Press Enter to close.")
		input.ReadString('\n')
	}
	if err != nil {
		os.Exit(1)
	}
}
