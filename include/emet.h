#ifndef EMET_H
#define EMET_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct EmetEngine EmetEngine;
typedef struct EmetProgram EmetProgram;

typedef struct EmetBytes {
    uint8_t *ptr;
    size_t len;
    size_t cap;
} EmetBytes;

typedef int32_t (*EmetHostCallback)(
    void *user_data,
    const uint8_t *effect_ptr,
    size_t effect_len,
    const uint8_t *op_ptr,
    size_t op_len,
    const uint8_t *args_cbor_ptr,
    size_t args_cbor_len,
    EmetBytes *out_result_cbor
);

EmetEngine *emet_engine_new(void);
void emet_engine_free(EmetEngine *engine);

int32_t emet_engine_set_host_callback(
    EmetEngine *engine,
    EmetHostCallback callback,
    void *user_data
);

int32_t emet_load_memory_project(
    const EmetEngine *engine,
    const uint8_t *files_cbor_ptr,
    size_t files_cbor_len,
    EmetProgram **out_program,
    EmetBytes *out_diag_cbor
);

void emet_program_free(EmetProgram *program);

int32_t emet_call_cbor(
    const EmetProgram *program,
    const uint8_t *req_cbor_ptr,
    size_t req_cbor_len,
    EmetBytes *out_resp_cbor
);

int32_t emet_compile_cbor(
    const EmetProgram *program,
    const uint8_t *req_cbor_ptr,
    size_t req_cbor_len,
    EmetBytes *out_artifact,
    EmetBytes *out_resp_cbor
);

int32_t emet_ide_query_cbor(
    const EmetEngine *engine,
    const uint8_t *req_cbor_ptr,
    size_t req_cbor_len,
    EmetBytes *out_resp_cbor
);

void emet_buffer_free(EmetBytes buf);

#ifdef __cplusplus
}
#endif

#endif /* EMET_H */
