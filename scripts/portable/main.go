// Portable fixed-workload PeerDrop benchmark. No remote command interface.
package main

import (
	"bufio"
	"context"
	"crypto/sha256"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/netip"
	"os"
	"os/exec"
	"os/signal"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"time"
)

var receiver, sender, binaryHash, suite string
var hashes = map[int]string{
	1:    "a4f60230a68cc7015c372bb8f667c3fa529d380556bbabcfa16a32fbc13e566f",
	100:  "d37d31741ff316aae1c0a8293aaea4af1d9e54fa478af567d3dbbacf3aca1d20",
	1024: "4f7acc90bc5c8373d5a880bb12c5e8454c6cf60836d27c64f3798bc5e917986c",
}
var sizes = []int{1, 100}

var tailnet = netip.MustParsePrefix("100.64.0.0/10")

func validPair(local, remote string) bool {
	a, err := netip.ParseAddr(local)
	b, err2 := netip.ParseAddr(remote)
	if err != nil || err2 != nil {
		return false
	}
	if local == "127.0.0.1" && remote == local {
		return true
	}
	return a != b && tailnet.Contains(a) && tailnet.Contains(b)
}

func localAddress() (string, error) {
	interfaces, err := net.Interfaces()
	if err != nil {
		return "", err
	}
	var found string
	for _, iface := range interfaces {
		name := strings.ToLower(iface.Name)
		if iface.Flags&net.FlagUp == 0 || !(strings.HasPrefix(name, "tailscale") || strings.HasPrefix(name, "utun")) {
			continue
		}
		addrs, err := iface.Addrs()
		if err != nil {
			continue
		}
		for _, addr := range addrs {
			ip, _, err := net.ParseCIDR(addr.String())
			if err != nil || ip.To4() == nil {
				continue
			}
			candidate := ip.String()
			if !tailnet.Contains(netip.MustParseAddr(candidate)) {
				continue
			}
			if found != "" && found != candidate {
				return "", errors.New("Multiple VPN addresses found. Use a paired build.")
			}
			found = candidate
		}
	}
	if found == "" {
		return "", errors.New("No Tailscale IPv4 address found. Connect Tailscale, then reopen.")
	}
	return found, nil
}

func prompt(input *bufio.Reader, question string) (string, error) {
	fmt.Print(question + " ")
	value, err := input.ReadString('\n')
	return strings.TrimSpace(value), err
}

func configure(input *bufio.Reader) error {
	if receiver == "" {
		local, err := localAddress()
		if err != nil {
			return err
		}
		receiver = local
	}
	fmt.Println("This PC:", receiver)
	if suite == "menu" {
		label := "Sender's Tailscale IPv4 address:"
		if sender != "" {
			label += " [Enter for " + sender + "]"
		}
		value, err := prompt(input, label)
		if err != nil {
			return err
		}
		if value != "" {
			sender = value
		}
	}
	if !validPair(receiver, sender) {
		return errors.New("Check the two Tailscale IPv4 addresses.")
	}
	fmt.Println("Allowed sender:", sender)
	if suite == "menu" {
		fmt.Println("1  Quick      1 MiB\n2  Standard   101 MiB\n3  Extended   2,134 MiB plus overhead, including pause and resume")
		choice, err := prompt(input, "Choose a test [1]:")
		if err != nil {
			return err
		}
		switch choice {
		case "", "1":
			suite = "quick"
		case "2":
			suite = "smoke"
		case "3":
			suite = "extended"
		default:
			return errors.New("Unknown test selection.")
		}
	}
	switch suite {
	case "quick":
		sizes = []int{1}
	case "smoke":
		sizes = []int{1, 100}
	case "extended":
		sizes = extendedSizes()
	default:
		return errors.New("Unknown test suite.")
	}
	return nil
}

func extendedSizes() []int {
	var plan []int
	for _, size := range []int{1, 100} {
		for i := 0; i < 10; i++ {
			plan = append(plan, size)
		}
	}
	return append(plan, 1024, 100)
}

func digest(path string) string {
	f, e := os.Open(path)
	if e != nil {
		return ""
	}
	defer f.Close()
	h := sha256.New()
	if _, e = io.Copy(h, f); e != nil {
		return ""
	}
	return fmt.Sprintf("%x", h.Sum(nil))
}

type session struct {
	sync.Mutex
	allowed string
	done    int
	grant   string
	finish  chan struct{}
}

func (s *session) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	host, _, err := net.SplitHostPort(r.RemoteAddr)
	if err != nil || host != s.allowed || r.Method != "GET" || r.URL.RawQuery != "" {
		w.WriteHeader(403)
		return
	}
	s.Lock()
	defer s.Unlock()
	w.Header().Set("Cache-Control", "no-store")
	switch {
	case r.URL.Path == "/plan":
		fmt.Fprint(w, len(sizes))
	case r.URL.Path == "/status":
		fmt.Fprint(w, s.done)
		if s.done == len(sizes) {
			select {
			case s.finish <- struct{}{}:
			default:
			}
		}
	case s.grant != "" && r.URL.Path == "/grant/"+strconv.Itoa(s.done):
		http.ServeFile(w, r, s.grant)
	default:
		w.WriteHeader(404)
	}
}

func receive(ctx context.Context, cli string, s *session, i int) error {
	root, err := os.MkdirTemp("", "PeerDrop-test-")
	if err != nil {
		return errors.New("Temporary folder unavailable.")
	}
	defer os.RemoveAll(root)
	inbox := filepath.Join(root, "inbox")
	if os.Mkdir(inbox, 0700) != nil {
		return errors.New("Cannot create test folder.")
	}
	command := func(args ...string) *exec.Cmd {
		c := exec.CommandContext(ctx, cli, args...)
		c.Dir = root
		c.Env = append(os.Environ(), "PEERDROP_HOME="+filepath.Join(root, "state"))
		return c
	}
	retry := suite == "extended" && i == len(sizes)-1
	args := []string{"serve", "--local", "--route-policy", "direct_only", "--timeout", "30m"}
	if !retry {
		args = append(args, "--once")
	}
	server := command(args...)
	out, err := server.StdoutPipe()
	if err != nil || server.Start() != nil {
		return errors.New("Cannot start the bundled PeerDrop program.")
	}
	defer func() {
		if server.ProcessState == nil {
			server.Process.Kill()
			server.Wait()
		}
	}()
	reader := bufio.NewReader(out)
	line, err := reader.ReadBytes('\n')
	var event struct{ Event string }
	if err != nil || json.Unmarshal(line, &event) != nil || event.Event != "ready" {
		return errors.New("PeerDrop did not become ready.")
	}
	grant := filepath.Join(root, "link.secret")
	if command("token", "create", "--into", inbox, "--uses", "1", "--expires", "30m", "--max-total-bytes", strconv.Itoa(sizes[i]<<20), "--link-file", grant).Run() != nil {
		return errors.New("Could not prepare the single-use transfer.")
	}
	s.Lock()
	s.grant = grant
	s.Unlock()
	fmt.Printf("Ready (%d/%d) for %d MiB. Keep this window open.\n", i+1, len(sizes), sizes[i])
	if retry {
		// A pause emits a receipt too. Keep the process alive for the same delivery's retry.
		for {
			line, e := reader.ReadBytes('\n')
			if e != nil {
				return errors.New("Recovery ended before completion.")
			}
			var result struct{ Event, State string }
			if json.Unmarshal(line, &result) == nil && result.Event == "received" && result.State == "arrived" {
				break
			}
		}
	} else {
		_, err = io.Copy(io.Discard, reader)
		waitErr := server.Wait()
		if err != nil || waitErr != nil {
			return errors.New("Transfer stopped or timed out.")
		}
	}
	s.Lock()
	s.grant = ""
	s.Unlock()
	entries, err := os.ReadDir(inbox)
	if err != nil || len(entries) != 1 || entries[0].Name() != "sample.bin" || !entries[0].Type().IsRegular() || digest(filepath.Join(inbox, "sample.bin")) != hashes[sizes[i]] {
		return errors.New("The test file did not match.")
	}
	fmt.Printf("Verified %d MiB.\n", sizes[i])
	s.Lock()
	s.done++
	s.Unlock()
	if i == len(sizes)-1 {
		// Let the sender get the final receipt before closing the session.
		select {
		case <-s.finish:
		case <-ctx.Done():
		case <-time.After(30 * time.Second):
		}
	}
	return nil
}

func run(ctx context.Context, cli string, ln net.Listener, peer string) error {
	s := &session{allowed: peer, finish: make(chan struct{}, 1)}
	server := http.Server{Handler: s, ReadHeaderTimeout: 4 * time.Second, WriteTimeout: 5 * time.Second, IdleTimeout: 5 * time.Second, MaxHeaderBytes: 4096}
	go server.Serve(ln)
	defer server.Close()
	for i := range sizes {
		if err := receive(ctx, cli, s, i); err != nil {
			return err
		}
	}
	shutdown, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	return server.Shutdown(shutdown)
}

func start() error {
	self, err := os.Executable()
	if err != nil {
		return err
	}
	cli := filepath.Join(filepath.Dir(self), "runtime", "peerdrop.exe")
	if binaryHash == "" || digest(cli) != binaryHash {
		return errors.New("Missing or changed PeerDrop program. Extract the whole ZIP first.")
	}
	ln, err := net.Listen("tcp4", net.JoinHostPort(receiver, "42734"))
	if err != nil {
		return errors.New("Cannot listen. Check Tailscale and close any other copy of the receiver.")
	}
	defer ln.Close()
	stop, cancel := signal.NotifyContext(context.Background(), os.Interrupt)
	defer cancel()
	ctx, expire := context.WithTimeout(stop, 30*time.Minute)
	defer expire()
	return run(ctx, cli, ln, sender)
}
func main() {
	if len(os.Args) == 2 && os.Args[1] == "--loopback" {
		receiver, sender = "127.0.0.1", "127.0.0.1"
	}
	if !interactive() {
		os.Exit(1)
	}
}

func interactive() bool {
	fmt.Println("PeerDrop | Private test receiver")
	input := bufio.NewReader(os.Stdin)
	defer prompt(input, "Press Enter to close.")
	if err := configure(input); err != nil {
		fmt.Println("Stopped:", err)
		return false
	}
	total := 0
	for _, n := range sizes {
		total += n
	}
	fmt.Printf("%d transfer(s), %d MiB plus overhead.\n", len(sizes), total)
	fmt.Println("Synthetic files are checked then deleted. No SSH or installation.")
	fmt.Println("Press Enter to start a 30-minute session. Ctrl+C stops it.")
	if _, err := input.ReadString('\n'); err != nil {
		return false
	}
	if err := start(); err != nil {
		fmt.Println("Stopped:", err)
		return false
	} else {
		fmt.Println("All files verified. Session ended.")
	}
	return true
}
