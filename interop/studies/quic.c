/* OpenSSL 3.5 loopback transport probe. No production listener or configurable network. */
#include <arpa/inet.h>
#include <openssl/err.h>
#include <openssl/quic.h>
#include <openssl/ssl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static void require(int ok, int line) {
    if (!ok) {
        fprintf(stderr, "probe stopped at %d, OpenSSL reason %d\n", line,
                ERR_GET_REASON(ERR_peek_last_error()));
        exit(1);
    }
}
#define CHECK(x) require(!!(x), __LINE__)

static const unsigned char protocol[] = "\x0b/peerdrop/2";

static int select_protocol(SSL *ssl, const unsigned char **chosen, unsigned char *len,
                           const unsigned char *offered, unsigned int size, void *arg) {
    (void)ssl;
    if (size != sizeof(protocol) - 1 || memcmp(offered, protocol, size) != 0) {
        *(int *)arg = 1;
        return SSL_TLSEXT_ERR_ALERT_FATAL;
    }
    *chosen = offered + 1;
    *len = offered[0];
    return SSL_TLSEXT_ERR_OK;
}

static void verify(SSL *conn, const char *pin) {
    unsigned int size = 0;
    const unsigned char *negotiated = NULL;
    SSL_get0_alpn_selected(conn, &negotiated, &size);
    CHECK(size == protocol[0] && memcmp(protocol + 1, negotiated, size) == 0);
    CHECK(SSL_get_verify_result(conn) == X509_V_OK);
    X509 *leaf = SSL_get0_peer_certificate(conn);
    CHECK(leaf != NULL);
    BIO *input = BIO_new_file(pin, "r");
    CHECK(input != NULL);
    X509 *expected = PEM_read_bio_X509(input, NULL, NULL, NULL);
    EVP_PKEY *peer = X509_get0_pubkey(leaf);
    CHECK(expected && peer && EVP_PKEY_is_a(peer, "ED25519"));
    if (EVP_PKEY_eq(peer, X509_get0_pubkey(expected)) != 1) {
        puts("wrong-key");
        exit(2);
    }
    X509_free(expected);
    BIO_free(input);
}

/* The parent supplies exact test vectors, including the four-byte frame lengths.
 * Compare against those bytes, never size an allocation from a network input. */
static void exchange(SSL *stream, int sending, const char *name) {
    unsigned char expected[16384], received[2048];
    FILE *input = fopen(name, "rb");
    CHECK(input);
    size_t total = fread(expected, 1, sizeof(expected), input);
    CHECK(total && feof(input) && fclose(input) == 0);
    if (sending) {
        CHECK(SSL_write(stream, expected, (int)total) == (int)total);
        return;
    }
    for (size_t offset = 0; offset < total;) {
        size_t remaining = total - offset;
        size_t limit = remaining < sizeof(received) ? remaining : sizeof(received);
        int n = SSL_read(stream, received, (int)limit);
        CHECK(n > 0 && memcmp(received, expected + offset, n) == 0);
        offset += n;
    }
}

static void finish(SSL *s) {
    CHECK(SSL_stream_conclude(s, 0));
    char extra;
    int n = SSL_read(s, &extra, 1);
    CHECK(n == 0 && SSL_get_error(s, n) == SSL_ERROR_ZERO_RETURN);
    SSL_free(s);
}

static void operation(SSL *conn, SSL *control, int sending, int reverse) {
    exchange(control, sending, reverse ? "back-offer" : "offer");
    exchange(control, !sending, reverse ? "back-accept" : "accept");
    SSL *data = sending ? SSL_new_stream(conn, SSL_STREAM_FLAG_UNI) : SSL_accept_stream(conn, 0);
    CHECK(data && SSL_get_stream_id(data) == (uint64_t)(reverse ? 3 : 2));
    CHECK(SSL_get_stream_type(data) == (int)(sending ? SSL_STREAM_TYPE_WRITE : SSL_STREAM_TYPE_READ));
    exchange(data, sending, reverse ? "back-data" : "data");
    if (!sending) {
        char more;
        int n = SSL_read(data, &more, 1);
        CHECK(n == 0 && SSL_get_error(data, n) == SSL_ERROR_ZERO_RETURN);
    } else {
        CHECK(SSL_stream_conclude(data, 0));
    }
    SSL_free(data);
    exchange(control, !sending, reverse ? "back-complete" : "complete");
    finish(control);
}

static void push(SSL *conn, int server, int persistent) {
    SSL *control = server ? SSL_accept_stream(conn, 0) : SSL_new_stream(conn, 0);
    CHECK(control && SSL_get_stream_id(control) == 0 && SSL_get_stream_type(control) == SSL_STREAM_TYPE_BIDI);
    exchange(control, !server, "hello");
    exchange(control, server, "hello");
    if (!persistent) {
        operation(conn, control, !server, 0);
        return;
    }
    /* The Python client opens 4. The server opens 1 for the other direction. */
    CHECK(server);
    SSL *first = SSL_accept_stream(conn, 0);
    CHECK(first && SSL_get_stream_id(first) == 4);
    operation(conn, first, 0, 0);
    SSL *back = SSL_new_stream(conn, 0);
    CHECK(back && SSL_get_stream_id(back) == 1);
    operation(conn, back, 1, 1);
    finish(control);
}

/* Exercise both openers independently of the one-transfer baseline above. */
static void streams(SSL *conn, int server) {
    for (int i = 0; i < 4; ++i) {
        int local = (i % 2 == server);
        SSL *stream = local ? SSL_new_stream(conn, 0) : SSL_accept_stream(conn, 0);
        CHECK(stream && SSL_get_stream_id(stream) == (uint64_t)(4 * (i / 2) + (i % 2)));
        exchange(stream, local, "hello");
        exchange(stream, !local, "hello");
        finish(stream);
    }
}

/* Keep the sibling control live while cancelling a one-way stream. */
static void interrupt(SSL *conn, int server, int stop) {
    SSL *ctl = server ? SSL_accept_stream(conn, 0) : SSL_new_stream(conn, 0);
    CHECK(ctl);
    exchange(ctl, !server, "hello");
    SSL *data = server ? SSL_accept_stream(conn, 0) : SSL_new_stream(conn, SSL_STREAM_FLAG_UNI);
    CHECK(data);
    exchange(data, !server, "data");
    exchange(ctl, server, "hello");
    uint64_t code = 1;
    if (stop && server) {
        SSL_free(data); /* OpenSSL sends STOP_SENDING(0) for an unfinished read. */
        data = NULL;
    } else if (!stop && !server) {
        SSL_STREAM_RESET_ARGS cancel = {.quic_error_code = 0};
        CHECK(SSL_stream_reset(data, &cancel, sizeof(cancel)));
    }
    exchange(ctl, stop == server, "hello");
    if (stop && !server) {
        CHECK(SSL_handle_events(conn));
        /* 3.5 may expose its automatic reset in response to STOP_SENDING as local. */
        int state = SSL_get_stream_write_state(data);
        CHECK(state == SSL_STREAM_STATE_RESET_REMOTE || state == SSL_STREAM_STATE_RESET_LOCAL);
        CHECK(SSL_write(data, "x", 1) <= 0);
        CHECK(SSL_get_stream_write_error_code(data, &code) == 1 && code == 0);
    } else if (!stop && server) {
        char more;
        CHECK(SSL_read(data, &more, 1) <= 0);
        CHECK(SSL_get_stream_read_state(data) == SSL_STREAM_STATE_RESET_REMOTE);
        CHECK(SSL_get_stream_read_error_code(data, &code) == 1 && code == 0);
    }
    SSL_free(data);
    exchange(ctl, !server, "hello");
    finish(ctl);
}

static SSL *bad_length(SSL *conn, int server) {
    SSL *control = server ? SSL_accept_stream(conn, 0) : SSL_new_stream(conn, 0);
    CHECK(control);
    uint32_t length = htonl(4097);
    if (server) {
        CHECK(SSL_read(control, &length, 4) == 4 && ntohl(length) > 4096);
    } else {
        CHECK(SSL_write(control, &length, 4) == 4);
    }
    return control;
}

int main(int argc, char **argv) {
    CHECK(argc == 3);
    const int server = !strcmp(argv[1], "listen");
    const char *test = argv[2];
    const char *key = server ? "server/identity.pem" : "client/identity.pem";
    const char *pin = server ? "client/public.pem" : "server/public.pem";
    SSL_CTX *ctx = SSL_CTX_new(server ? OSSL_QUIC_server_method() : OSSL_QUIC_client_method());
    CHECK(ctx);
    if (server || strcmp(test, "missing-client")) {
        CHECK(SSL_CTX_use_certificate_chain_file(ctx, key) == 1);
        CHECK(SSL_CTX_use_PrivateKey_file(ctx, key, SSL_FILETYPE_PEM) == 1);
    }
    CHECK(SSL_CTX_load_verify_locations(ctx, pin, NULL) == 1);
    SSL_CTX_set_verify(ctx, SSL_VERIFY_PEER | SSL_VERIFY_FAIL_IF_NO_PEER_CERT, NULL);
    int rejected = 0;
    SSL_CTX_set_alpn_select_cb(ctx, select_protocol, &rejected);
    struct sockaddr_in addr = {.sin_family = AF_INET, .sin_port = htons(41323),
                               .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    int fd = socket(AF_INET, SOCK_DGRAM, 0);
    CHECK(fd >= 0);
    SSL *listener = NULL, *conn;
    if (server) {
        CHECK(bind(fd, (struct sockaddr *)&addr, sizeof(addr)) == 0);
        listener = SSL_new_listener(ctx, 0);
        CHECK(listener && SSL_set_fd(listener, fd) && SSL_listen(listener));
        puts("ready");
        fflush(stdout);
        conn = SSL_accept_connection(listener, 0);
        CHECK(conn);
        if (SSL_accept(conn) != 1) {
            if (rejected) {
                puts("wrong-alpn");
                return 2;
            }
            if (!strcmp(test, "missing-client") &&
                ERR_GET_REASON(ERR_peek_error()) == SSL_R_PEER_DID_NOT_RETURN_A_CERTIFICATE) {
                puts("no-client-certificate");
                return 2;
            }
            CHECK(0);
        }
    } else {
        BIO_ADDR *where = BIO_ADDR_new();
        CHECK(where && BIO_ADDR_rawmake(where, AF_INET, &addr.sin_addr, sizeof(addr.sin_addr), addr.sin_port));
        conn = SSL_new(ctx);
        CHECK(conn && SSL_set_fd(conn, fd) && SSL_set1_initial_peer_addr(conn, where));
        BIO_ADDR_free(where);
        const unsigned char *offer = !strcmp(test, "alpn") ? (const unsigned char *)"\x0b/peerdrop/1" : protocol;
        CHECK(SSL_set_alpn_protos(conn, offer, sizeof(protocol) - 1) == 0);
        if (SSL_connect(conn) != 1) {
            CHECK(!strcmp(test, "alpn") || !strcmp(test, "missing-client"));
            return 2;
        }
        if (!strcmp(test, "missing-client")) {
            /* Let the server process our empty certificate message. Send no application data. */
            SSL_shutdown_ex(conn, SSL_SHUTDOWN_FLAG_WAIT_PEER, NULL, 0);
            return 2;
        }
    }
    CHECK(SSL_set_default_stream_mode(conn, SSL_DEFAULT_STREAM_MODE_NONE));
    int mismatch = !strcmp(test, server ? "client-key" : "server-key");
    verify(conn, mismatch ? "other/public.pem" : pin);
    int malformed = !strcmp(test, "length");
    SSL *invalid = NULL;
    if (malformed)
        invalid = bad_length(conn, server);
    else if (!strcmp(test, "streams"))
        streams(conn, server);
    else if (!strcmp(test, "stop") || !strcmp(test, "reset"))
        interrupt(conn, server, !strcmp(test, "stop"));
    else
        push(conn, server, !strcmp(test, "persistent"));
    SSL_SHUTDOWN_EX_ARGS done = {.quic_error_code = malformed ? 1 : 0};
    if (server == malformed) {
        CHECK(SSL_shutdown_ex(conn, SSL_SHUTDOWN_FLAG_RAPID, &done, sizeof(done)) >= 0);
    } else {
        SSL_CONN_CLOSE_INFO info;
        CHECK(SSL_shutdown_ex(conn, SSL_SHUTDOWN_FLAG_WAIT_PEER, NULL, 0) >= 0);
        CHECK(SSL_get_conn_close_info(conn, &info, sizeof(info)) == 1);
        CHECK(!(info.flags & (SSL_CONN_CLOSE_FLAG_LOCAL | SSL_CONN_CLOSE_FLAG_TRANSPORT)));
        CHECK(info.error_code == done.quic_error_code);
    }
    SSL_free(invalid);
    SSL_free(conn);
    SSL_free(listener);
    SSL_CTX_free(ctx);
    close(fd);
    return 0;
}
