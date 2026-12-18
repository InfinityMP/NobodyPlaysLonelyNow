// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 7d3682a (native/probe/src/unqual.h).
// <ENV>_TYPEOF_UNQUAL(x): the type of x without const or volatile. C23's typeof_unqual where the compiler has it
// (clang 19, GCC 14); before that, the type of x read as a value: C11 6.3.2.1p2's lvalue conversion drops the
// qualifiers, and the comma operator makes x a value (the PS5 build is clang 18). Not for arrays (they decay).
#ifndef NPLN_UNQUAL_H
#define NPLN_UNQUAL_H

#if (defined(__clang__) && __clang_major__ >= 19) || (!defined(__clang__) && defined(__GNUC__) && __GNUC__ >= 14)
#define NPLN_TYPEOF_UNQUAL(x) __typeof_unqual__(x)
#else
#define NPLN_TYPEOF_UNQUAL(x) __typeof__(((void)0, (x)))
#endif

#endif
