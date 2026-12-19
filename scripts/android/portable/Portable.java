package io.peerdrop.portable;

import android.app.Activity;
import android.os.Bundle;
import android.view.WindowManager;
import android.widget.*;
import java.io.*;
import java.net.*;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.util.*;
import java.util.concurrent.TimeUnit;
import org.json.JSONObject;

// One foreground test: receive one known file through a one-use grant.
public final class Portable extends Activity {
    private static final int PORT = 42734;
    private static final File NULL = new File("/dev/null");

    private Spinner own;
    private EditText allowed;
    private Button start;
    private TextView label;
    private Run current;

    @Override public void onCreate(Bundle saved) {
        super.onCreate(saved);
        LinearLayout page = new LinearLayout(this);
        page.setOrientation(LinearLayout.VERTICAL);
        page.setFitsSystemWindows(true);
        page.setPadding(48, 48, 48, 48);
        own = new Spinner(this);
        allowed = new EditText(this);
        allowed.setSingleLine();
        allowed.setHint("Sender IPv4");
        start = new Button(this);
        start.setText("Start test");
        start.setOnClickListener(v -> begin());
        label = new TextView(this);
        label.setText("Turn Tailscale on, then start. Keep this screen open.");
        label.setAccessibilityLiveRegion(TextView.ACCESSIBILITY_LIVE_REGION_POLITE);
        page.addView(caption("This phone's Tailscale address", own));
        page.addView(own);
        page.addView(caption("Operator's Tailscale address", allowed));
        page.addView(allowed);
        page.addView(start);
        page.addView(label);
        setContentView(page);
    }

    private TextView caption(String text, android.view.View field) {
        TextView view = new TextView(this);
        view.setText(text);
        field.setId(android.view.View.generateViewId());
        view.setLabelFor(field.getId());
        return view;
    }

    @Override protected void onResume() {
        super.onResume();
        List<String> found = new ArrayList<>();
        try {
            for (NetworkInterface net : Collections.list(NetworkInterface.getNetworkInterfaces())) {
                for (InetAddress ip : Collections.list(net.getInetAddresses())) {
                    if (net.isUp() && Gate.tailscale(ip.getHostAddress())) found.add(ip.getHostAddress());
                }
            }
        } catch (SocketException e) {
            label.setText("Cannot list network addresses");
        }
        ArrayAdapter<String> list = new ArrayAdapter<>(this, android.R.layout.simple_spinner_item, found);
        list.setDropDownViewResource(android.R.layout.simple_spinner_dropdown_item);
        own.setAdapter(list);
    }

    @Override protected void onStop() {
        super.onStop();
        if (current != null) {
            current.halt();
            current = null;
            finished("Stopped. Start again for a new test.");
        }
    }

    private void begin() {
        String mine = (String) own.getSelectedItem();
        String operator = allowed.getText().toString().trim();
        if (mine == null) {
            label.setText("No Tailscale IPv4 address found. Turn Tailscale on, then reopen this app.");
        } else if (!Gate.tailscale(operator)) {
            label.setText("The operator's address must be a Tailscale IPv4 address (100.64.0.0/10).");
        } else {
            getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
            start.setEnabled(false);
            allowed.setEnabled(false);
            own.setEnabled(false);
            current = new Run(mine, operator);
            current.start();
        }
    }

    private void finished(String text) {
        getWindow().clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        start.setEnabled(true);
        allowed.setEnabled(true);
        own.setEnabled(true);
        label.setText(text);
    }

    private final class Run extends Thread {
        private final String mine, operator;
        // Its own folder: a stopped run may still be deleting the one before.
        private final File work = new File(getFilesDir(), "run-" + System.nanoTime());
        private final File grant = new File(work, "grant");
        private final File inbox = new File(work, "inbox");
        private volatile boolean stopped;
        private volatile int verified;
        private Process serving;
        private ServerSocket control;

        Run(String mine, String operator) {
            this.mine = mine;
            this.operator = operator;
        }

        private void say(String text) {
            runOnUiThread(() -> {
                if (current == this) label.setText(text);
            });
        }

        // stdout is piped only for serve; nothing the command prints is logged.
        private synchronized Process command(boolean piped, String... args) throws IOException {
            if (stopped) throw new IOException("stopped");
            List<String> line = new ArrayList<>();
            line.add(getApplicationInfo().nativeLibraryDir + "/libpeerdrop.so");
            Collections.addAll(line, args);
            ProcessBuilder builder = new ProcessBuilder(line).directory(work)
                    .redirectError(ProcessBuilder.Redirect.to(NULL));
            if (!piped) builder.redirectOutput(ProcessBuilder.Redirect.to(NULL));
            builder.environment().put("PEERDROP_HOME", new File(work, "home").getPath());
            return builder.start();
        }

        @Override public void run() {
            String result = "Failed";
            try {
                // What a killed app left behind.
                File[] old = getFilesDir().listFiles((dir, name) -> name.startsWith("run-"));
                if (old != null) for (File folder : old) delete(folder);
                if (!work.mkdir()) throw new IOException("cannot make the work folder");
                synchronized (this) {
                    if (stopped) return;
                    control = new ServerSocket();
                    control.setReuseAddress(true);
                    control.bind(new InetSocketAddress(InetAddress.getByName(mine), PORT));
                }
                say("Starting the receiver...");
                synchronized (this) {
                    serving = command(true, "serve", "--once", "--local", "--route-policy", "direct_only",
                            "--timeout", "15m");
                }
                try (BufferedReader events = new BufferedReader(
                        new InputStreamReader(serving.getInputStream(), StandardCharsets.UTF_8))) {
                    for (String line; (line = events.readLine()) != null; ) {
                        if (!"ready".equals(new JSONObject(line).optString("event")) || grant.exists()) continue;
                        Process create = command(false, "token", "create", "--into", "inbox", "--uses", "1",
                                "--max-total-bytes", String.valueOf(Gate.BYTES), "--link-file", "grant");
                        if (!create.waitFor(30, TimeUnit.SECONDS) || create.exitValue() != 0) {
                            throw new IOException("cannot make the grant");
                        }
                        Thread http = new Thread(this::listen);
                        http.setDaemon(true);
                        http.start();
                        say("Waiting for the operator at http://" + mine + ":" + PORT);
                    }
                }
                int exit = serving.waitFor();
                if (exit == 0 && Gate.arrived(inbox)) {
                    verified = 1;
                    grant.delete();
                    say("Passed: sample.bin verified. Status stays available for 60 seconds.");
                    Thread.sleep(60_000);
                    result = "Passed: sample.bin verified. Test files removed.";
                } else {
                    result = "Failed: no verified sample.bin arrived (receiver exit " + exit + ").";
                }
            } catch (BindException e) {
                result = "Failed: port " + PORT + " is not available on " + mine;
            } catch (Exception e) {
                result = "Failed: " + e.getClass().getSimpleName();
            } finally {
                boolean cancelled = stopped;
                halt();
                delete(work);
                String report = result;
                if (!cancelled) runOnUiThread(() -> {
                    if (current != this) return;
                    current = null;
                    finished(report);
                });
            }
        }

        synchronized void halt() {
            stopped = true;
            interrupt();
            if (serving != null) serving.destroy();
            try {
                if (control != null) control.close();
            } catch (IOException ignored) {
            }
        }

        private void listen() {
            while (!control.isClosed()) {
                try (Socket peer = control.accept()) {
                    if (!peer.getInetAddress().getHostAddress().equals(operator)) continue;
                    peer.setSoTimeout(5000);
                    answer(peer);
                } catch (IOException ignored) {
                    // One bad request, or the socket closed.
                }
            }
        }

        private void answer(Socket peer) throws IOException {
            InputStream in = peer.getInputStream();
            StringBuilder request = new StringBuilder();
            // shortcut: one request at a time and only its first line is read; enough for one operator.
            for (int c; request.length() < 256 && (c = in.read()) >= 0 && c != '\n'; ) {
                if (c != '\r') request.append((char) c);
            }
            String path = Gate.path(request.toString());
            // Drain the headers up to the blank line, so that closing does not reset the reply.
            for (int c, read = 0, ends = 1; read < 8192 && ends < 2 && (c = in.read()) >= 0; read++) {
                if (c == '\n') ends++;
                else if (c != '\r') ends = 0;
            }
            OutputStream out = peer.getOutputStream();
            if (path.equals("/plan")) {
                reply(out, "200 OK", 1);
                out.write('1');
            } else if (path.equals("/status")) {
                reply(out, "200 OK", 1);
                out.write('0' + verified);
            } else if (path.equals("/grant/0") && grant.isFile()) {
                reply(out, "200 OK", grant.length());
                Files.copy(grant.toPath(), out);
            } else {
                reply(out, "404 Not Found", 0);
            }
        }

        private void reply(OutputStream out, String status, long length) throws IOException {
            out.write(("HTTP/1.1 " + status + "\r\nContent-Type: text/plain\r\nContent-Length: " + length
                    + "\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n")
                    .getBytes(StandardCharsets.US_ASCII));
        }
    }

    private static void delete(File file) {
        File[] inside = Files.isSymbolicLink(file.toPath()) ? null : file.listFiles();
        if (inside != null) for (File child : inside) delete(child);
        file.delete();
    }
}
