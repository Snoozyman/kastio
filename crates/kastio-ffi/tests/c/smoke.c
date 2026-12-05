/* SPDX-License-Identifier: MIT OR Apache-2.0 */
/*
 * C smoke test for kastio.h: a source and a sink on loopback go through
 * handshake, ready, CONFIG and KEY frames, close and free. Built and run by
 * `cargo xtask check` under AddressSanitizer.
 */

#define _POSIX_C_SOURCE 200809L

#include <pthread.h>
#include <stdio.h>
#include <string.h>
#include <time.h>

#include "kastio.h"

static const char CAPS[] =
    "{\"video\":[{\"codec\":\"h264\",\"profile\":\"high\",\"maxWidth\":1920,"
    "\"maxHeight\":1080,\"maxFps\":30}],"
    "\"audio\":[{\"codec\":\"aac-lc\",\"rates\":[48000],\"channels\":2}]}";
static const char SESSION_ID[] = "00112233445566778899aabbccddeeff";

typedef struct {
    pthread_mutex_t lock;
    pthread_cond_t changed;
    int streaming;
    int closed;
    int got_select;
    int got_key;
} side;

static void update(side *s, int *field) {
    pthread_mutex_lock(&s->lock);
    *field = 1;
    pthread_cond_broadcast(&s->changed);
    pthread_mutex_unlock(&s->lock);
}

static int wait_for(side *s, int *field, const char *what) {
    struct timespec deadline;
    clock_gettime(CLOCK_REALTIME, &deadline);
    deadline.tv_sec += 5;
    pthread_mutex_lock(&s->lock);
    while (!*field) {
        if (pthread_cond_timedwait(&s->changed, &s->lock, &deadline) != 0) {
            pthread_mutex_unlock(&s->lock);
            fprintf(stderr, "timed out waiting for %s\n", what);
            return 0;
        }
    }
    pthread_mutex_unlock(&s->lock);
    return 1;
}

static void on_state(void *user, int32_t state) {
    side *s = user;
    if (state == KASTIO_STATE_STREAMING) update(s, &s->streaming);
    if (state == KASTIO_STATE_CLOSED) update(s, &s->closed);
}

static void on_select(void *user, const char *json) {
    side *s = user;
    if (strstr(json, "\"select\"")) update(s, &s->got_select);
}

static void on_frame(void *user, const kastio_frame *frame, uint64_t render_at_us) {
    side *s = user;
    (void)render_at_us;
    if ((frame->flags & KASTIO_FLAG_KEY) && frame->len == 3 && memcmp(frame->data, "idr", 3) == 0)
        update(s, &s->got_key);
}

static kastio_callbacks callbacks(side *s) {
    kastio_callbacks cb;
    memset(&cb, 0, sizeof cb);
    cb.struct_size = sizeof cb;
    cb.user_data = s;
    cb.on_state = on_state;
    cb.on_select = on_select;
    cb.on_frame = on_frame;
    return cb;
}

static kastio_status send(kastio_session *s, uint8_t flags, const char *data) {
    kastio_frame f;
    memset(&f, 0, sizeof f);
    f.struct_size = sizeof f;
    f.type = KASTIO_TYPE_VIDEO;
    f.flags = flags;
    f.track = 1;
    f.pts_us = 1000;
    f.data = (const uint8_t *)data;
    f.len = strlen(data);
    return kastio_send_frame(s, &f);
}

#define CHECK(cond)                                                              \
    do {                                                                         \
        if (!(cond)) {                                                           \
            fprintf(stderr, "%s:%d: %s failed: %s\n", __FILE__, __LINE__, #cond, \
                    kastio_last_error());                                        \
            return 1;                                                            \
        }                                                                        \
    } while (0)

int main(void) {
    side src = {PTHREAD_MUTEX_INITIALIZER, PTHREAD_COND_INITIALIZER, 0, 0, 0, 0};
    side snk = {PTHREAD_MUTEX_INITIALIZER, PTHREAD_COND_INITIALIZER, 0, 0, 0, 0};
    uint8_t token[32];
    memset(token, 7, sizeof token);

    kastio_config cfg;
    memset(&cfg, 0, sizeof cfg);
    cfg.struct_size = sizeof cfg;
    cfg.device_name = "smoke";
    cfg.capabilities_json = CAPS;
    cfg.token = token;
    cfg.session_id = SESSION_ID;

    CHECK(kastio_abi_version() == KASTIO_ABI_VERSION);

    kastio_callbacks src_cb = callbacks(&src);
    kastio_session *source = NULL;
    CHECK(kastio_source_listen(&cfg, &src_cb, &source) == KASTIO_OK);

    kastio_stats st;
    memset(&st, 0, sizeof st);
    st.struct_size = sizeof st;
    CHECK(kastio_get_stats(source, &st) == KASTIO_OK);
    CHECK(st.bound_port != 0);

    char uri[128];
    snprintf(uri, sizeof uri, "cast://127.0.0.1:%u?b=ws&s=%s", (unsigned)st.bound_port, SESSION_ID);
    kastio_callbacks snk_cb = callbacks(&snk);
    kastio_session *sink = NULL;
    CHECK(kastio_sink_connect(uri, &cfg, &snk_cb, &sink) == KASTIO_OK);

    CHECK(wait_for(&snk, &snk.got_select, "select"));
    CHECK(kastio_sink_ready(sink, 1) == KASTIO_OK);
    CHECK(wait_for(&src, &src.streaming, "streaming"));

    CHECK(send(source, KASTIO_FLAG_CONFIG, "sps") == KASTIO_OK);
    CHECK(send(source, KASTIO_FLAG_KEY, "idr") == KASTIO_OK);
    CHECK(wait_for(&snk, &snk.got_key, "key frame"));

    CHECK(kastio_close(source) == KASTIO_OK);
    CHECK(wait_for(&snk, &snk.closed, "sink closed"));

    kastio_free(source);
    kastio_free(sink);
    kastio_free(NULL);

    /* A listening sink, as an iPad behind a USB port forward. */
    side lsn = {PTHREAD_MUTEX_INITIALIZER, PTHREAD_COND_INITIALIZER, 0, 0, 0, 0};
    kastio_callbacks lsn_cb = callbacks(&lsn);
    kastio_session *listening = NULL;
    CHECK(kastio_sink_listen(&cfg, &lsn_cb, true, &listening) == KASTIO_OK);
    memset(&st, 0, sizeof st);
    st.struct_size = sizeof st;
    CHECK(kastio_get_stats(listening, &st) == KASTIO_OK);
    CHECK(st.bound_port != 0);
    kastio_free(listening);
    puts("kastio C smoke test passed");
    return 0;
}
