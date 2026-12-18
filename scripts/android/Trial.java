package io.peerdrop.trial;

import android.app.Activity;
import android.os.Bundle;
import android.widget.TextView;
import java.io.*;
import java.util.*;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.atomic.AtomicBoolean;
import org.json.JSONObject;

// Hardware probe. Keep the receiver and its state in the app sandbox.
public final class Trial extends Activity {
    private static final Set<String> receiving = ConcurrentHashMap.newKeySet();
    private static final AtomicBoolean started = new AtomicBoolean();

    private Process run(String... args) throws IOException {
        List<String> cmd = new ArrayList<>();
        cmd.add(getApplicationInfo().nativeLibraryDir + "/libpeerdrop.so");
        Collections.addAll(cmd, args);
        ProcessBuilder builder = new ProcessBuilder(cmd).directory(getFilesDir());
        if ("serve".equals(args[0])) {
            builder.environment().put("LD_PRELOAD", getApplicationInfo().nativeLibraryDir + "/libquota.so");
        }
        builder.environment().put("PEERDROP_HOME", new File(getFilesDir(), "state").getPath());
        builder.redirectError(ProcessBuilder.Redirect.appendTo(new File(getFilesDir(), "errors")));
        return builder.start();
    }

    // An emulator behind NAT can initiate both transfers. Only a test
    // install provisioned with both private link files takes this path.
    private String transfer(String... args) throws Exception {
        Process process = run(args);
        try (BufferedReader lines = new BufferedReader(new InputStreamReader(process.getInputStream()))) {
            String line = lines.readLine();
            if (line == null) return "no_reply";
            JSONObject reply = new JSONObject(line);
            return reply.optString("reason", reply.optString("state", "unknown"));
        } finally {
            process.waitFor();
        }
    }

    private void roundTrip(TextView label) throws Exception {
        File folder = new File(getFilesDir(), "roundtrip");
        String result = "use a fresh test install";
        if (folder.mkdir()) {
            String got = transfer("fetch", "--from", "fetch.link", "--into", "roundtrip",
                    "--local", "--experimental-compress", "--attempts", "1", "--timeout", "90s");
            result = "Fetch " + got;
            if (got.equals("arrived") && new File(folder, "fixture.bin").isFile()) {
                String sent = transfer("send", "roundtrip/fixture.bin", "--to", "return.link",
                        "--local", "--experimental-compress", "--attempts", "1", "--timeout", "90s");
                result += "\nReturn " + sent;
            }
        }
        String report = result;
        runOnUiThread(() -> label.setText(report));
    }

    @Override public void onCreate(Bundle saved) {
        super.onCreate(saved);
        TextView label = new TextView(this);
        label.setText("PeerDrop recovery test");
        setContentView(label);
        if (!started.compareAndSet(false, true)) return;
        new Thread(() -> {
            try {
                if (new File(getFilesDir(), "fetch.link").isFile()
                        && new File(getFilesDir(), "return.link").isFile()) {
                    roundTrip(label);
                    return;
                }
                Process server = run("serve", "--local", "--port", "43218");
                BufferedReader lines = new BufferedReader(new InputStreamReader(server.getInputStream()));
                try (PrintWriter events = new PrintWriter(new FileOutputStream(
                        new File(getFilesDir(), "events"), true), true)) {
                    String line;
                    while ((line = lines.readLine()) != null) {
                        JSONObject msg = new JSONObject(line);
                        String event = msg.optString("event");
                        if ("receiving".equals(event)) receiving.add(msg.getString("id"));
                        if ("received".equals(event)) receiving.remove(msg.optString("id"));
                        events.println(event + " " + msg.optString("state") + " " + msg.optString("reason"));
                        if ("ready".equals(event) && !new File(getFilesDir(), "link").exists()) {
                            run("token", "create", "--into", "inbox", "--link-file", "link",
                                "--expires", "1h").waitFor();
                        }
                    }
                }
            } catch (Exception e) {
                throw new IllegalStateException(e);
            } finally {
                receiving.clear();
                started.set(false);
            }
        }).start();
    }

    @Override protected void onStop() {
        super.onStop();
        List<String> active = new ArrayList<>(receiving);
        if (active.isEmpty()) return;
        new Thread(() -> {
            try {
                for (String id : active) run("pause", id, "--backgrounded").waitFor();
            } catch (Exception e) {
                throw new IllegalStateException(e);
            }
        }).start();
    }
}
