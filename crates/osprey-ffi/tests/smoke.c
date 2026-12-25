/*
 * Drives the core through osprey.h alone, as the Swift app will: two devices in one process, over
 * loopback TLS. Built and run by c_smoke.rs. Argument: an empty folder to work in.
 */

#include <errno.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

#include "osprey.h"

#define MAX_EVENTS 512
#define MAX_SECRETS 8
#define WAIT_SECONDS 20
#define HARD_LIMIT_SECONDS 60
#define PATH_SIZE 1024
#define JSON_SIZE 2048

typedef struct Secret {
    char name[64];
    uint8_t value[OSPREY_SECRET_MAX];
    size_t length;
} Secret;

/* One device, with what its callbacks collected. */
typedef struct Device {
    const char *name;
    pthread_mutex_t lock;
    pthread_cond_t changed;
    char *events[MAX_EVENTS];
    int count;
    int total;
    Secret secrets[MAX_SECRETS];
    int secret_count;
    OspreyContext *context;
    OspreyInfo info;
    char destination[PATH_SIZE];
} Device;

static void fail(const char *format, ...) {
    va_list args;
    va_start(args, format);
    fprintf(stderr, "smoke: ");
    vfprintf(stderr, format, args);
    fprintf(stderr, "\n");
    va_end(args);
    exit(1);
}

static void check(int32_t code, int32_t expected, const char *call) {
    if (code != expected) {
        fail("%s returned %d, expected %d", call, code, expected);
    }
}

static void on_event(const char *json, void *user_data) {
    Device *device = user_data;
    pthread_mutex_lock(&device->lock);
    if (device->count == MAX_EVENTS) {
        fail("%s: too many events", device->name);
    }
    device->events[device->count] = strdup(json);
    device->count += 1;
    device->total += 1;
    pthread_cond_broadcast(&device->changed);
    pthread_mutex_unlock(&device->lock);
}

static int32_t secret_get(const char *name, uint8_t *buffer, size_t capacity, size_t *out_length,
                          void *user_data) {
    Device *device = user_data;
    for (int i = 0; i < device->secret_count; i += 1) {
        Secret *secret = &device->secrets[i];
        if (strcmp(secret->name, name) == 0) {
            if (secret->length > capacity) {
                return 2;
            }
            memcpy(buffer, secret->value, secret->length);
            *out_length = secret->length;
            return OSPREY_SECRET_FOUND;
        }
    }
    return OSPREY_SECRET_MISSING;
}

static int32_t secret_set(const char *name, const uint8_t *value, size_t length, void *user_data) {
    Device *device = user_data;
    if (device->secret_count == MAX_SECRETS || length > OSPREY_SECRET_MAX ||
        strlen(name) >= sizeof device->secrets[0].name) {
        return 2;
    }
    Secret *secret = &device->secrets[device->secret_count];
    strcpy(secret->name, name);
    memcpy(secret->value, value, length);
    secret->length = length;
    device->secret_count += 1;
    return 0;
}

static void start(Device *device, const char *name, const char *root) {
    char data[PATH_SIZE];
    char config[JSON_SIZE];
    device->name = name;
    pthread_mutex_init(&device->lock, NULL);
    pthread_cond_init(&device->changed, NULL);
    snprintf(data, sizeof data, "%s/%s-data", root, name);
    snprintf(device->destination, sizeof device->destination, "%s/%s-destination", root, name);
    if (mkdir(device->destination, 0700) != 0) {
        fail("mkdir failed: %s", strerror(errno));
    }
    snprintf(config, sizeof config,
             "{\"name\":\"%s\",\"model\":\"Smoke\",\"data_dir\":\"%s\",\"destination\":\"%s\","
             "\"listen\":\"127.0.0.1:0\"}",
             name, data, device->destination);
    OspreyCallbacks callbacks = {on_event, secret_get, secret_set, device};
    check(osprey_start(config, &callbacks, &device->info, &device->context), OSPREY_OK, "osprey_start");
    if (device->info.port == 0 || strlen(device->info.device_id) != OSPREY_DEVICE_ID_SIZE - 1) {
        fail("osprey_start gave no port or device id");
    }
}

/*
 * Waits for an event holding both strings and takes it from the list. The caller owns the
 * result. Events it passes over stay, as they may be read later.
 */
static char *wait_event(Device *device, const char *first, const char *second) {
    struct timespec deadline;
    clock_gettime(CLOCK_REALTIME, &deadline);
    deadline.tv_sec += WAIT_SECONDS;
    pthread_mutex_lock(&device->lock);
    for (;;) {
        for (int i = 0; i < device->count; i += 1) {
            char *event = device->events[i];
            if (strstr(event, first) != NULL && (second == NULL || strstr(event, second) != NULL)) {
                memmove(&device->events[i], &device->events[i + 1],
                        sizeof(char *) * (size_t)(device->count - i - 1));
                device->count -= 1;
                pthread_mutex_unlock(&device->lock);
                return event;
            }
        }
        if (pthread_cond_timedwait(&device->changed, &device->lock, &deadline) == ETIMEDOUT) {
            fail("%s: no event with %s and %s", device->name, first, second ? second : "(any)");
        }
    }
}

/* The value of "id", which comes first after the event name. */
static uint64_t id_of(const char *event) {
    const char *id = strstr(event, "\"id\":");
    if (id == NULL) {
        fail("no id in an event");
    }
    return strtoull(id + 5, NULL, 10);
}

static void expect_ended(Device *device, uint64_t id, const char *state) {
    char needle[64];
    snprintf(needle, sizeof needle, "\"event\":\"ended\",\"id\":%llu,", (unsigned long long)id);
    char *ended = wait_event(device, needle, NULL);
    if (strstr(ended, state) == NULL) {
        fail("%s: expected %s, got %s", device->name, state, ended);
    }
    free(ended);
}

static uint64_t send_file(Device *from, const Device *to, const char *path, int pinned) {
    char request[JSON_SIZE];
    char pin[128] = "";
    uint64_t id = 0;
    if (pinned) {
        snprintf(pin, sizeof pin, "\"device_id\":\"%s\",", to->info.device_id);
    }
    snprintf(request, sizeof request, "{\"host\":\"127.0.0.1\",\"port\":%u,%s\"paths\":[\"%s\"]}",
             (unsigned)to->info.port, pin, path);
    check(osprey_send(from->context, request, &id), OSPREY_OK, "osprey_send");
    return id;
}

static void write_source(const char *path, unsigned char *bytes, size_t length) {
    for (size_t i = 0; i < length; i += 1) {
        bytes[i] = (unsigned char)((i * 31 + 7) % 251);
    }
    FILE *file = fopen(path, "wb");
    if (file == NULL || fwrite(bytes, 1, length, file) != length || fclose(file) != 0) {
        fail("cannot write %s", path);
    }
}

static void compare(const char *path, const unsigned char *bytes, size_t length) {
    unsigned char *arrived = malloc(length + 1);
    FILE *file = fopen(path, "rb");
    if (file == NULL) {
        fail("%s did not arrive", path);
    }
    size_t read = fread(arrived, 1, length + 1, file);
    fclose(file);
    if (read != length || memcmp(arrived, bytes, length) != 0) {
        fail("%s differs from what was sent", path);
    }
    free(arrived);
}

int main(int argc, char **argv) {
    if (argc != 2) {
        fail("usage: smoke <empty folder>");
    }
    /* The default action of SIGALRM ends the process, whatever is stuck. */
    alarm(HARD_LIMIT_SECONDS);

    const char *root = argv[1];
    static Device sender;
    static Device receiver;
    start(&sender, "sender", root);
    start(&receiver, "receiver", root);

    char source[PATH_SIZE];
    char arrived[PATH_SIZE];
    size_t length = 300 * 1024 + 17;
    unsigned char *bytes = malloc(length);
    snprintf(source, sizeof source, "%s/payload.bin", root);
    snprintf(arrived, sizeof arrived, "%s/payload.bin", receiver.destination);
    write_source(source, bytes, length);

    /* A stranger can send while the receiver is visible, and a person accepts. */
    check(osprey_set_visible(receiver.context, true), OSPREY_OK, "osprey_set_visible");
    uint64_t sent = send_file(&sender, &receiver, source, 0);
    char *ask = wait_event(&receiver, "\"event\":\"ask\"", "payload.bin");
    if (strstr(ask, sender.info.device_id) == NULL) {
        fail("the ask does not name the sending device: %s", ask);
    }
    uint64_t incoming = id_of(ask);
    free(ask);
    check(osprey_respond_to_ask(receiver.context, incoming, true), OSPREY_OK, "osprey_respond_to_ask");
    check(osprey_respond_to_ask(receiver.context, incoming, true), OSPREY_ERR_UNKNOWN_ID, "a second answer");
    expect_ended(&sender, sent, "\"state\":\"done\"");
    expect_ended(&receiver, incoming, "\"state\":\"done\"");
    compare(arrived, bytes, length);
    printf("smoke: file sent and compared, %zu bytes\n", length);

    /* After pairing, the receiver can hide. The sender pins it, and a person declines. */
    char code[OSPREY_CODE_SIZE];
    char request[JSON_SIZE];
    uint64_t pairing = 0;
    check(osprey_pair_show_code(receiver.context, code), OSPREY_OK, "osprey_pair_show_code");
    snprintf(request, sizeof request, "{\"host\":\"127.0.0.1\",\"port\":%u,\"code\":\"%s\"}",
             (unsigned)receiver.info.port, code);
    check(osprey_pair(sender.context, request, &pairing), OSPREY_OK, "osprey_pair");
    free(wait_event(&sender, "\"event\":\"paired\"", receiver.info.device_id));
    free(wait_event(&receiver, "\"event\":\"paired\"", sender.info.device_id));
    check(osprey_set_visible(receiver.context, false), OSPREY_OK, "osprey_set_visible");

    sent = send_file(&sender, &receiver, source, 1);
    ask = wait_event(&receiver, "\"event\":\"ask\"", "\"trust\":\"paired\"");
    incoming = id_of(ask);
    free(ask);
    check(osprey_respond_to_ask(receiver.context, incoming, false), OSPREY_OK, "osprey_respond_to_ask");
    expect_ended(&sender, sent, "\"state\":\"declined\"");
    expect_ended(&receiver, incoming, "\"state\":\"declined\"");
    printf("smoke: paired, then declined\n");

    /* The sender cancels while the prompt is open, and it closes on the other side. */
    sent = send_file(&sender, &receiver, source, 1);
    ask = wait_event(&receiver, "\"event\":\"ask\"", NULL);
    incoming = id_of(ask);
    free(ask);
    check(osprey_cancel(sender.context, sent), OSPREY_OK, "osprey_cancel");
    expect_ended(&sender, sent, "\"state\":\"cancelled\"");
    expect_ended(&receiver, incoming, "\"state\":\"cancelled\"");
    printf("smoke: cancelled\n");

    /* Bad input comes back as a code. */
    uint64_t unused = 0;
    check(osprey_send(sender.context, "{", &unused), OSPREY_ERR_ARGUMENT, "osprey_send with bad JSON");
    check(osprey_send(NULL, "{}", &unused), OSPREY_ERR_ARGUMENT, "osprey_send with no context");
    check(osprey_cancel(sender.context, 9999), OSPREY_ERR_UNKNOWN_ID, "osprey_cancel of an unknown id");

    /* A text over 1 MiB has its own code, so the app can say what is wrong. Port 1 is closed. */
    const char *head = "{\"host\":\"127.0.0.1\",\"port\":1,\"texts\":[\"";
    const char *tail = "\"]}";
    size_t text_size = 1024 * 1024 + 1;
    char *large = malloc(strlen(head) + text_size + strlen(tail) + 1);
    if (large == NULL) {
        fail("no memory for a large text");
    }
    char *end = stpcpy(large, head);
    memset(end, 'a', text_size);
    strcpy(end + text_size, tail);
    check(osprey_send(sender.context, large, &unused), OSPREY_ERR_TEXT_TOO_LARGE, "osprey_send of a large text");
    free(large);

    /* A stop with an Ask on show ends it, and nothing arrives afterwards. */
    sent = send_file(&sender, &receiver, source, 1);
    ask = wait_event(&receiver, "\"event\":\"ask\"", NULL);
    free(ask);
    check(osprey_stop(receiver.context), OSPREY_OK, "osprey_stop");
    expect_ended(&sender, sent, "\"state\":\"cancelled\"");
    check(osprey_stop(sender.context), OSPREY_OK, "osprey_stop");
    int after_stop = sender.total + receiver.total;
    struct timespec pause = {0, 200 * 1000 * 1000};
    nanosleep(&pause, NULL);
    if (sender.total + receiver.total != after_stop) {
        fail("an event arrived after osprey_stop");
    }
    free(bytes);
    printf("smoke: ok\n");
    return 0;
}
