// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 7d3682a (native/probe/src/online/nx_json.h).
// A small reader of JSON text for the answers of the network the mod signs in on (nested objects and arrays, which
// a flat `"key":` search cannot walk). No allocation, no tree: a value is a pointer to its first
// character inside the NUL-terminated text, NULL for "not there"; every function takes NULL and answers "no".
// What is read comes from a server: nothing here trusts it (nesting is followed 32 deep, then the text is malformed).
#ifndef NPLN_NX_JSON_H
#define NPLN_NX_JSON_H

#include <stddef.h>
#include <stdint.h>

const char *nxj_value(const char *text);                  // the first value of a text (leading blanks skipped)
const char *nxj_end(const char *v);                       // just past the value; NULL when it is malformed
const char *nxj_get(const char *obj, const char *key);    // the value of key in an object; NULL when absent or no object
int nxj_is_object(const char *v);
int nxj_is_array(const char *v);
int nxj_is_string(const char *v);
// A string, unescaped into UTF-8. nxj_str: 1 only when it fits whole (else out is ""). nxj_text: as much as fits,
// cut between two characters; 1 when v is a string.
int nxj_str(const char *v, char *out, size_t cap);
int nxj_text(const char *v, char *out, size_t cap);
int nxj_int(const char *v, int64_t *out);                 // a whole number (a fraction is cut)
int nxj_id(const char *v, int64_t *out);                  // a number, or a string of digits (ids are written both ways)
int nxj_bool(const char *v, int *out);                    // true / false
const char *nxj_first(const char *array);                 // the first element; NULL for an empty one or no array
const char *nxj_next(const char *element);                // the element after it; NULL at the end

// s as the inside of a JSON string (quotes, backslashes and control characters escaped). The length written, 0 when
// cap is too small (out is "" then).
size_t nxj_escape(const char *s, char *out, size_t cap);

#endif
