// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 7d3682a (native/probe/tests/test_update.c).
// The version order (updater/upd_semver.c).
#undef NDEBUG
#include "../src/product.h"
#include "../src/updater/upd_semver.h"

#include <assert.h>
#include <stdio.h>
#include <string.h>

static void semver(void) {
    UpdSemVer a, b;
    static const char *const bad[] = {"", "1", "1.2", "1.2.3.4", "01.2.3", "1.02.3", "1.2.3-", "1.2.3-rc..1", "1.2.3-01", "v1.2.3", "1.2.x",
                                      "1.2.3 ", "1.2.3-rc 1", "1.2.3+", "1234567890.1.1"};
    for (size_t i = 0; i < sizeof bad / sizeof bad[0]; i++) assert(!upd_semver_parse(bad[i], &a));
    assert(upd_semver_parse("1.2.3", &a) && a.major == 1 && a.minor == 2 && a.patch == 3 && !a.pre[0]);
    assert(upd_semver_parse("1.5.1-rc.2+build.7", &a) && !strcmp(a.pre, "rc.2") && upd_semver_is_rc(&a));
    assert(upd_semver_parse("0.1.20-" NPLN_PRODUCT_ID ".1", &a) && !upd_semver_is_rc(&a));
    // ascending, each older than the next (semver.org, section 11)
    static const char *const order[] = {"0.9.9",      "1.0.0-alpha", "1.0.0-alpha.1", "1.0.0-alpha.beta", "1.0.0-beta", "1.0.0-beta.2",
                                        "1.0.0-beta.11", "1.0.0-rc.1", "1.0.0-rc.2",    "1.0.0-rc.10",      "1.0.0",      "1.0.1",
                                        "1.1.0",      "1.10.0",      "2.0.0"};
    for (size_t i = 0; i + 1 < sizeof order / sizeof order[0]; i++) {
        assert(upd_semver_parse(order[i], &a) && upd_semver_parse(order[i + 1], &b));
        assert(upd_semver_cmp(&a, &b) < 0 && upd_semver_cmp(&b, &a) > 0 && upd_semver_cmp(&a, &a) == 0);
        assert(upd_semver_older(order[i], order[i + 1]) && !upd_semver_older(order[i + 1], order[i]));
    }
    assert(!upd_semver_older("dev", "1.0.0") && !upd_semver_older("1.0.0", "dev") && !upd_semver_older("1.0.0", "1.0.0+x"));
    for (int i = 0; i < 3; i++) {
        static const char *const rc[] = {"1.0.0-rc1", "1.0.0-rc.1.fix", "1.0.0-beta.1"};
        assert(upd_semver_parse(rc[i], &a) && !upd_semver_is_rc(&a));
    }
    char text[UPD_SEMVER_TEXT];
    assert(upd_tag_version("v1.5.0", &a, text) && !strcmp(text, "1.5.0"));
    assert(upd_tag_version("v1.5.1-rc.1", &a, text) && upd_tag_version("alpha-v1.5.1-rc.1", &a, text) && !strcmp(text, "1.5.1-rc.1"));
    assert(!upd_tag_version("alpha-v1.5.1", &a, text) && !upd_tag_version("1.5.0", &a, text) && !upd_tag_version("nightly", &a, text) &&
           !upd_tag_version("v1.5.0 --source x", &a, text) && !upd_tag_version("alpha-v1.5.1-beta.1", &a, text));
    printf("versions: what parses, the semver order, release candidates, the tags of a release\n");
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    semver();
    printf("test_update: OK (semver part)\n");
    return 0;
}
