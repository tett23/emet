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

typedef int32_t (*EmetHostFnCallback)(
    void *user_data,
    const uint8_t *module_ptr,
    size_t module_len,
    const uint8_t *fn_ptr,
    size_t fn_len,
    const uint8_t *args_cbor_ptr,
    size_t args_cbor_len,
    EmetBytes *out_result_cbor
);

EmetBytes emet_bytes_new(const uint8_t *ptr, size_t len);

EmetEngine *emet_engine_new(void);
void emet_engine_free(EmetEngine *engine);

int32_t emet_engine_set_host_callback(
    EmetEngine *engine,
    EmetHostCallback callback,
    void *user_data
);

int32_t emet_engine_register_host_module_cbor(
    EmetEngine *engine,
    const uint8_t *spec_cbor_ptr,
    size_t spec_cbor_len,
    EmetHostFnCallback fn_callback,
    void *user_data,
    EmetBytes *out_diag_cbor
);

int32_t emet_engine_unregister_host_module(
    EmetEngine *engine,
    const uint8_t *name_ptr,
    size_t name_len
);

int32_t emet_engine_clear_host_modules(EmetEngine *engine);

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

int32_t emet_explain_cbor(
    const uint8_t *code_ptr,
    size_t code_len,
    EmetBytes *out_resp_cbor
);

void emet_buffer_free(EmetBytes buf);

#ifdef __cplusplus
}
#endif

#endif /* EMET_H */
