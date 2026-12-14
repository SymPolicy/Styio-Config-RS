#ifndef STYIO_CONFIG_H
#define STYIO_CONFIG_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct styio_config_snapshot styio_config_snapshot;
/* Borrowed UTF-8; keep valid and immutable until the call returns. */
typedef struct { const uint8_t *data; size_t len; } styio_config_input;
/* Owned, not NUL-terminated. Release both value and error with bytes_free. */
typedef struct { const uint8_t *data; size_t len; } styio_config_bytes;
typedef struct {
    styio_config_snapshot *snapshot;
    styio_config_bytes error;
} styio_config_load_result;
typedef struct {
    styio_config_bytes value;
    styio_config_bytes error;
} styio_config_byte_result;

/* On failure the snapshot or value is null; error contains UTF-8 JSON. */
styio_config_load_result styio_config_compile(styio_config_input module, styio_config_input source);
styio_config_load_result styio_config_compile_file(styio_config_input path);
styio_config_byte_result styio_config_snapshot_bytes(const styio_config_snapshot *snapshot);
styio_config_byte_result styio_config_call(const styio_config_snapshot *snapshot,
    styio_config_input name, styio_config_input arguments_json, size_t steps, size_t depth);
/* Null is accepted. Free each non-null result once, after all its readers finish. */
void styio_config_snapshot_free(styio_config_snapshot *snapshot);
void styio_config_bytes_free(styio_config_bytes bytes);

#ifdef __cplusplus
}
#endif
#endif
