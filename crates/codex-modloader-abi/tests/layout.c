/* SPDX-License-Identifier: Apache-2.0 */
#include <stddef.h>
#include <stdio.h>
#include "cm_mod.h"

static const ModEntry entry = cm_mod_entry;

uint32_t cm_mod_entry(const HostApi *host, const Init *init, const ModApi **mod_api) {
    (void)host;
    (void)init;
    (void)mod_api;
    return Status_Ok;
}

#define TYPE(T) printf(#T " %zu %zu\n", sizeof(T), _Alignof(T))
#define FIELD(T, F) printf(#T "." #F " %zu %zu\n", offsetof(T, F), sizeof(((T *)0)->F))
#define VALUE(T, V) printf(#T "::" #V " %u\n", (unsigned)(T##_##V))

int main(void) {
#include "layout-checks.inc"
    return entry(NULL, NULL, NULL) != Status_Ok;
}
