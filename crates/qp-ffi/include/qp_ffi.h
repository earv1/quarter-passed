#ifndef QP_FFI_H
#define QP_FFI_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct QpClientHandle QpClientHandle;

typedef void (*QpEventCallbackFn)(
    void *user_data,
    const char *event_json_utf8
);

void qp_string_free(char *ptr);

/* Stateless helpers */
char *qp_default_paths(void);
char *qp_demo_preview_snapshot(void);

/* Opaque daemon client handle */
QpClientHandle *qp_client_new(const char *init_json);
void qp_client_free(QpClientHandle *handle);

char *qp_client_ensure_daemon(QpClientHandle *handle);
char *qp_client_snapshot(QpClientHandle *handle);
char *qp_client_rpc(QpClientHandle *handle, const char *req_json);
char *qp_client_emit(QpClientHandle *handle, const char *req_json);

/* Live event push subscription (auto-reconnecting background task) */
char *qp_client_subscribe(
    QpClientHandle *handle,
    const char *patterns_json,
    QpEventCallbackFn event_cb,
    void *user_data
);
char *qp_client_unsubscribe(QpClientHandle *handle);

#ifdef __cplusplus
}
#endif

#endif /* QP_FFI_H */
