// The mod's catalogs: native/package/i18n/<lang>.json, shipped as mods/__MOD_ID__/i18n/<lang>.json.
// For now every key answers its English text. Load the player's language at start (the runtime gives it)
// and merge npln/mod-core/i18n/<lang>.json under "npln.".
#include "mod.h"

const char *mod_tr(const char *key, const char *en) {
    (void)key;
    return en;
}
