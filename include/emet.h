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

int32_t emet_program_exports_cbor(
    const EmetProgram *program,
    EmetBytes *out_resp_cbor
);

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

/* Parsing by the host (Emet ADR 0063). The callback returns the { cst, ast, errors }
 * CBOR of peg-hs for the grammar of emet_grammar_source(): 0 on success, 1 when the
 * CBOR carries recovered syntax errors, any other value on failure. Emet calls the
 * free function exactly once for every non-NULL out_cbor, whatever the result. */
typedef int32_t (*EmetParserCallback)(
    void *user,
    const uint8_t *source,
    size_t source_len,
    uint8_t **out_cbor,
    size_t *out_len
);
typedef void (*EmetParserFree)(void *user, uint8_t *ptr, size_t len);

int32_t emet_set_parser_callback(EmetParserCallback parse, EmetParserFree free, void *user);
int32_t emet_clear_parser_callback(void);
EmetBytes emet_grammar_source(void); /* grammar/Emet.hpeg as UTF-8; free with emet_buffer_free */

#ifdef __cplusplus
}
#endif

#endif /* EMET_H */
