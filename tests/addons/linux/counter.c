// Linux x86-64 synthetic protocol fixture. No runtime, filesystem or network.
// Match the host's compact sorted JSON exactly, including every record key.
// This tiny one-task fixture deliberately rejects all other wire profiles.
static long call(long number, long fd, const char *data, long size) {
    long result;
    __asm__ volatile("syscall" : "=a"(result)
                     : "a"(number), "D"(fd), "S"(data), "d"(size)
                     : "rcx", "r11", "memory", "cc");
    return result;
}

__attribute__((noreturn)) static void finish(long status) {
    call(60, status, 0, 0);
    __builtin_unreachable();
}

static char frame[512];
static const char *pos;

static void read_frame(void) {
    for (unsigned i = 0; i < sizeof(frame); ++i) {
        if (call(0, 0, &frame[i], 1) != 1 || !frame[i]) finish(1);
        if (frame[i] == '\n') {
            frame[i] = 0;
            pos = frame;
            return;
        }
    }
    finish(2);
}

static void take(const char *literal) {
    while (*literal) {
        if (*pos++ != *literal++) finish(3);
    }
}

static void end(const char *suffix) {
    take(suffix);
    if (*pos) finish(4);
}

static void token(char out[33]) {
    for (int i = 0; i < 32; ++i) {
        char c = *pos++;
        if (!(('0' <= c && c <= '9') || ('a' <= c && c <= 'f'))) finish(5);
        out[i] = c;
    }
    out[32] = 0;
}

static void send(const char *text) {
    long len = 0;
    while (text[len]) ++len;
    while (len > 0) {
        long n = call(1, 1, text, len);
        if (n <= 0) finish(6);
        text += n;
        len -= n;
    }
}

__attribute__((noreturn, force_align_arg_pointer)) void _start(void) {
    char id[33], nonce[33], stream[33], cursor[33];
    read_frame();
    take("{\"id\":\"");
    token(id);
    take("\",\"method\":\"hello\",\"params\":{\"grants\":[\"task.lifecycle\"],\"nonce\":\"");
    token(nonce);
    end("\",\"protocol\":1}}");
    send("{\"id\":\"");
    send(id);
    send("\",\"result\":{\"id\":\"example.counter\",\"nonce\":\"");
    send(nonce);
    send("\",\"protocol\":1}}\n");
    send("{\"id\":\"sub\",\"method\":\"subscribe\",\"params\":{\"topics\":[\"task.lifecycle\"]}}\n");

    read_frame();
    take("{\"id\":\"sub\",\"result\":{\"stream\":\"");
    token(stream);
    end("\",\"topics\":[\"task.lifecycle\"]}}");

    read_frame();
    take("{\"method\":\"event\",\"params\":{\"record\":{\"elapsed_ms\":42,"
         "\"event_id\":\"e1\",\"revision\":2,\"state\":\"done\",\"task_id\":\"t1\"},"
         "\"seq\":1,\"stream\":\"");
    take(stream);
    end("\",\"topic\":\"task.lifecycle\"}}");
    send("{\"id\":\"ack\",\"method\":\"ack\",\"params\":{\"seq\":1,\"stream\":\"");
    send(stream);
    send("\"}}\n");

    // Stop can cancel the queued ACK reply. Only acknowledge shutdown after
    // exactly one complete done event and no other task or field.
    read_frame();
    take("{\"id\":\"");
    if (pos[0] == 'a' && pos[1] == 'c' && pos[2] == 'k') {
        take("ack\",\"result\":{\"cursor\":\"");
        token(cursor);
        end("\"}}");
        read_frame();
        take("{\"id\":\"");
    }
    token(id);
    end("\",\"method\":\"shutdown\",\"params\":{\"reason\":\"stop\"}}");
    send("{\"id\":\"");
    send(id);
    send("\",\"result\":{}}\n");
    finish(0);
}
