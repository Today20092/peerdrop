package io.peerdrop.portable;

import java.io.File;
import java.io.FileInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.security.MessageDigest;
import java.security.NoSuchAlgorithmException;

// What the control port and the check accept. No Android types: build.ps1 runs main().
final class Gate {
    static final int BYTES = 1 << 20;
    static final String SHA256 = "a4f60230a68cc7015c372bb8f667c3fa529d380556bbabcfa16a32fbc13e566f";

    /** An IPv4 literal in Tailscale's 100.64.0.0/10. Never looks up a name. */
    static boolean tailscale(String ip) {
        if (!ip.matches("100(\\.(0|[1-9][0-9]{0,2})){3}")) return false;
        String[] part = ip.split("\\.");
        int second = Integer.parseInt(part[1]);
        return second >= 64 && second <= 127
                && Integer.parseInt(part[2]) <= 255 && Integer.parseInt(part[3]) <= 255;
    }

    /** The path of a GET request line, or "" for anything else. */
    static String path(String line) {
        String[] word = line.split(" ");
        return word.length == 3 && word[0].equals("GET") && word[2].startsWith("HTTP/1.") ? word[1] : "";
    }

    /** The inbox holds sample.bin, exactly, and no other delivery. */
    static boolean arrived(File inbox) throws IOException, NoSuchAlgorithmException {
        String[] names = inbox.list((dir, name) -> !name.startsWith(".peerdrop"));
        File file = new File(inbox, "sample.bin");
        if (names == null || names.length != 1 || !file.isFile() || file.length() != BYTES) return false;
        MessageDigest digest = MessageDigest.getInstance("SHA-256");
        try (InputStream in = new FileInputStream(file)) {
            byte[] buffer = new byte[65536];
            for (int n; (n = in.read(buffer)) > 0; ) digest.update(buffer, 0, n);
        }
        StringBuilder hex = new StringBuilder();
        for (byte b : digest.digest()) hex.append(String.format("%02x", b & 255));
        return hex.toString().equals(SHA256);
    }

    public static void main(String[] args) throws Exception {
        assert tailscale("100.64.0.1") && tailscale("100.80.0.23") && tailscale("100.127.255.255");
        for (String no : new String[] {"", "100.63.0.1", "100.128.0.1", "10.0.0.1", "100.64.0.256",
                "100.64.0", "100.64.0.1 ", "100.064.0.1", "localhost"}) {
            assert !tailscale(no) : no;
        }
        assert path("GET /plan HTTP/1.1").equals("/plan");
        assert path("POST /plan HTTP/1.1").isEmpty() && path("").isEmpty();
        File inbox = new File(args[0]);
        assert inbox.mkdir() && !arrived(inbox);
        File sample = new File(inbox, "sample.bin");
        try (java.io.FileOutputStream out = new java.io.FileOutputStream(sample)) {
            out.write(new byte[BYTES]); // right size, wrong bytes
        }
        assert !arrived(inbox);
        assert sample.delete() && inbox.delete();
        System.out.println("gate ok");
    }
}
