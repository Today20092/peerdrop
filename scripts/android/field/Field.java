package io.peerdrop.field;

import android.app.Activity;
import android.net.ConnectivityManager;
import android.net.NetworkCapabilities;
import android.os.Bundle;
import android.view.View;
import android.view.WindowManager;
import android.widget.*;
import java.io.*;
import java.net.*;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.security.MessageDigest;
import java.util.*;
import java.util.concurrent.TimeUnit;
import org.json.*;

// Runs a list of PeerDrop commands on the phone's own network and reports each
// result. field.py on the other computer gives the list and keeps the results.
public final class Field extends Activity {
    private TextView label;
    private Button button;
    private File work;

    @Override public void onCreate(Bundle saved) {
        super.onCreate(saved);
        LinearLayout page = new LinearLayout(this);
        page.setOrientation(LinearLayout.VERTICAL);
        page.setFitsSystemWindows(true);
        page.setPadding(48, 96, 48, 48);
        label = new TextView(this);
        label.setTextSize(20);
        label.setPadding(0, 0, 0, 48);
        label.setText("Turn Wi-Fi off and Tailscale on. The test uses about " + getString("megabytes")
                + " MB of mobile data. Keep this screen open.");
        label.setAccessibilityLiveRegion(View.ACCESSIBILITY_LIVE_REGION_POLITE);
        button = new Button(this);
        button.setText("Start");
        button.setOnClickListener(v -> {
            button.setEnabled(false);
            getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
            new Thread(this::run).start();
        });
        page.addView(label);
        page.addView(button);
        setContentView(page);
        work = new File(getFilesDir(), "field");
    }

    /** What build.ps1 put into the app: the operator's address and the data it uses. */
    private String getString(String name) {
        try (InputStream in = getAssets().open(name)) {
            return new String(in.readAllBytes(), StandardCharsets.UTF_8).trim();
        } catch (IOException e) {
            return "?";
        }
    }

    private void say(String text) {
        runOnUiThread(() -> label.setText(text));
    }

    private void run() {
        JSONArray results = new JSONArray();
        String end = "Done. Thank you. You can delete this app now.";
        try {
            delete(work);
            if (!work.mkdir()) throw new IOException("no work folder");
            say("Asking the other computer for the test list...");
            JSONArray plan = new JSONArray(http("plan", null));
            for (int n = 0; n < plan.length(); n++) {
                JSONObject step = plan.getJSONObject(n);
                say("Step " + (n + 1) + " of " + plan.length() + ": " + step.getString("say"));
                JSONObject result = new JSONObject().put("name", step.getString("name")).put("network", network());
                try {
                    one(step, result);
                } catch (Exception e) {
                    result.put("error", e.toString());
                }
                results.put(result);
            }
            delete(work);
            // The VPN may take a moment to come back.
            for (int n = 0; ; n++) {
                try {
                    http("results", results.toString());
                    break;
                } catch (IOException e) {
                    if (n == 60) throw e;
                    say("Turn Tailscale on, so that the results can be sent...");
                    Thread.sleep(3000);
                }
            }
        } catch (Exception e) {
            end = "Failed: " + e + "\nClose the app and start again.";
        }
        say(end);
        runOnUiThread(() -> getWindow().clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON));
    }

    private void one(JSONObject step, JSONObject result) throws Exception {
        if (step.has("ask")) {
            ask(step.getString("ask"));
        }
        if (step.has("file")) { // a link, or any other text
            Files.write(new File(work, step.getString("file")).toPath(), step.getString("text").getBytes(StandardCharsets.UTF_8));
        }
        if (step.has("make")) {
            Random random = new Random();
            byte[] block = new byte[1 << 20];
            try (OutputStream out = new FileOutputStream(new File(work, step.getString("make")))) {
                for (int n = 0; n < step.getInt("mib"); n++) {
                    random.nextBytes(block);
                    out.write(block);
                }
            }
        }
        if (step.has("run")) {
            JSONArray args = step.getJSONArray("run");
            List<String> line = new ArrayList<>();
            line.add(getApplicationInfo().nativeLibraryDir + "/libpeerdrop.so");
            for (int n = 0; n < args.length(); n++) line.add(args.getString(n));
            File out = new File(work, "stdout");
            long start = System.nanoTime();
            ProcessBuilder builder = new ProcessBuilder(line).directory(work).redirectOutput(out)
                    .redirectError(new File("/dev/null"));
            builder.environment().put("PEERDROP_HOME", new File(work, "home").getPath());
            builder.environment().put("TMPDIR", getCacheDir().getPath());
            Process process = builder.start();
            if (!process.waitFor(step.optLong("kill_after_ms", 900_000), TimeUnit.MILLISECONDS)) {
                process.destroyForcibly().waitFor();
                result.put("killed", true);
            }
            result.put("seconds", (System.nanoTime() - start) / 1e9).put("exit", process.exitValue());
            result.put("reply", new String(Files.readAllBytes(out.toPath()), StandardCharsets.UTF_8));
        }
        if (step.has("sha256")) {
            MessageDigest digest = MessageDigest.getInstance("SHA-256");
            try (InputStream in = new FileInputStream(new File(work, step.getString("sha256")))) {
                byte[] buffer = new byte[1 << 16];
                for (int n; (n = in.read(buffer)) > 0; ) digest.update(buffer, 0, n);
            }
            StringBuilder hex = new StringBuilder();
            for (byte b : digest.digest()) hex.append(String.format("%02x", b & 255));
            result.put("sha256", hex.toString());
        }
    }

    private void ask(String text) throws InterruptedException {
        Object gate = new Object();
        boolean[] go = {false};
        runOnUiThread(() -> {
            label.setText(text);
            button.setText("Continue");
            button.setEnabled(true);
            button.setOnClickListener(v -> {
                button.setEnabled(false);
                synchronized (gate) {
                    go[0] = true;
                    gate.notify();
                }
            });
        });
        synchronized (gate) {
            while (!go[0]) gate.wait();
        }
        Thread.sleep(3000);
    }

    /** Fixed words only: which kinds of network are in use now. */
    private String network() {
        ConnectivityManager manager = getSystemService(ConnectivityManager.class);
        NetworkCapabilities now = manager.getNetworkCapabilities(manager.getActiveNetwork());
        if (now == null) return "none";
        String kind = "";
        if (now.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR)) kind += " cellular";
        if (now.hasTransport(NetworkCapabilities.TRANSPORT_WIFI)) kind += " wifi";
        if (now.hasTransport(NetworkCapabilities.TRANSPORT_VPN)) kind += " vpn";
        return kind.trim();
    }

    private String http(String path, String body) throws IOException {
        HttpURLConnection call = (HttpURLConnection) new URL("http://" + getString("operator") + "/" + path).openConnection();
        call.setConnectTimeout(8000);
        call.setReadTimeout(30_000);
        if (body != null) {
            call.setDoOutput(true);
            call.getOutputStream().write(body.getBytes(StandardCharsets.UTF_8));
        }
        try (InputStream in = call.getInputStream()) {
            return new String(in.readAllBytes(), StandardCharsets.UTF_8);
        } finally {
            call.disconnect();
        }
    }

    private static void delete(File file) {
        File[] inside = Files.isSymbolicLink(file.toPath()) ? null : file.listFiles();
        if (inside != null) for (File child : inside) delete(child);
        file.delete();
    }
}
