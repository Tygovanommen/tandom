#!/usr/bin/env bash
# Creates a projects folder with workspaces in the plugin's disk format, to run the app
# against by hand or under Xvfb (TANDOM_PROJECTS_DIR=<dir>):
#
#   acme/  two repos (backend: Laravel-like, frontend: Nuxt-like) in main/, each with a bare
#         "origin" under .remotes/, and ticket LOGIN-42 with a worktree per repo, one commit
#         that is not pushed and a few uncommitted changes; backend also has a branch
#         release/1.0 (on origin too) that changes routes/api.php
#   chat/  single-repo workspace (main/ is the clone) with one modified file
#   crm-portal/ ... warehouse-scanner-app-with-a-long-name/   twelve more small single-repo
#         workspaces (the user has dozens), each with a bare origin; "kassa" also has a ticket
#
# Usage: scripts/make-fixture.sh [target-dir]   (default /tmp/ws-projects; it is replaced)
set -euo pipefail
here="$(cd "$(dirname "$0")/.." && pwd)"
dir="${1:-/tmp/ws-projects}"
samples="$here/crates/app/fixtures/samples"
rm -rf "$dir"
mkdir -p "$dir/.remotes"
g() { git -c user.name=fixture -c user.email=fixture@example.com -c init.defaultBranch=main -c advice.detachedHead=false -c push.negotiate=false "$@"; }

# repo <clone-dir> <remote-name>: commit what is in the folder and push it to a new bare origin
publish() {
  local clone="$1" remote="$dir/.remotes/$2.git"
  g init -q --bare "$remote"
  g -C "$clone" init -q -b main
  g -C "$clone" add -A
  g -C "$clone" commit -q -m "Initial commit"
  g -C "$clone" remote add origin "$remote"
  g -C "$clone" push -q -u origin main
}

# ---- acme: backend -------------------------------------------------------------------------
b="$dir/acme/main/backend"
mkdir -p "$b/app/Http/Controllers" "$b/app/Http/Requests" "$b/app/Models" "$b/app/Services" "$b/routes" \
  "$b/tests/Feature" "$b/config" "$b/resources/views/auth" "$b/vendor/laravel"
cat > "$b/app/Http/Controllers/LoginController.php" <<'PHP'
<?php

namespace App\Http\Controllers;

use App\Http\Requests\LoginRequest;
use App\Models\User;
use Illuminate\Http\JsonResponse;
use Illuminate\Support\Facades\Hash;

class LoginController extends Controller
{
    public function store(LoginRequest $request): JsonResponse
    {
        $user = User::where('email', $request->email)->first();

        if (! $user || ! Hash::check($request->password, $user->password)) {
            return response()->json(['message' => 'Invalid login'], 422);
        }

        return response()->json(['token' => $user->createToken('web')->plainTextToken]);
    }
}
PHP
cat > "$b/app/Http/Controllers/LogoutController.php" <<'PHP'
<?php

namespace App\Http\Controllers;

use Illuminate\Http\Request;

class LogoutController extends Controller
{
    public function destroy(Request $request)
    {
        $request->user()->currentAccessToken()->delete();

        return response()->noContent();
    }
}
PHP
cat > "$b/app/Http/Requests/LoginRequest.php" <<'PHP'
<?php

namespace App\Http\Requests;

use Illuminate\Foundation\Http\FormRequest;

class LoginRequest extends FormRequest
{
    public function rules(): array
    {
        return ['email' => 'required|email', 'password' => 'required|string'];
    }
}
PHP
cat > "$b/app/Models/User.php" <<'PHP'
<?php

namespace App\Models;

use Illuminate\Foundation\Auth\User as Authenticatable;

class User extends Authenticatable
{
    protected $fillable = ['name', 'email', 'password'];
    protected $hidden = ['password'];
}
PHP
cp "$samples/sample.php" "$b/app/Services/TicketFinder.php"
cat > "$b/routes/api.php" <<'PHP'
<?php

use App\Http\Controllers\LogoutController;
use Illuminate\Support\Facades\Route;

Route::post('/logout', [LogoutController::class, 'destroy'])->middleware('auth:sanctum');
PHP
cat > "$b/routes/web.php" <<'PHP'
<?php

use Illuminate\Support\Facades\Route;

Route::view('/', 'welcome');
PHP
cat > "$b/tests/Feature/LoginTest.php" <<'PHP'
<?php

test('a user can log in', function () {
    $this->postJson('/api/login', ['email' => 'a@b.nl', 'password' => 'secret'])->assertOk();
});
PHP
printf '<?php\n\nreturn [\n    %s => env(%s, %s),\n];\n' "'name'" "'APP_NAME'" "'acme'" > "$b/config/app.php"
printf '<form method="post" action="/login">\n    @csrf\n    <input name="email" type="email">\n    <button>Login</button>\n</form>\n' > "$b/resources/views/auth/login.blade.php"
cp "$samples/sample.json" "$b/composer.json"
printf '#!/usr/bin/env php\n<?php\n\nrequire __DIR__."/vendor/autoload.php";\n' > "$b/artisan"
printf '/vendor\n.env\n' > "$b/.gitignore"
printf 'APP_NAME=acme\nAPP_ENV=local\nDB_DATABASE=acme\n' > "$b/.env"
printf '<?php // not searched, not shown\n' > "$b/vendor/laravel/Login.php"
cp "$samples/sample.md" "$b/README.md"
publish "$b" acme-backend

# ---- acme: frontend ------------------------------------------------------------------------
f="$dir/acme/main/frontend"
mkdir -p "$f/pages" "$f/components" "$f/composables" "$f/assets/css" "$f/node_modules/vue"
cp "$samples/sample.vue" "$f/components/Counter.vue"
cat > "$f/pages/index.vue" <<'VUE'
<script setup lang="ts">
const { user } = useAuth()
</script>

<template>
  <main>
    <h1>Welcome {{ user?.name }}</h1>
    <NuxtLink to="/login">Login</NuxtLink>
  </main>
</template>
VUE
cat > "$f/composables/useAuth.ts" <<'TS'
interface User {
  name: string
  email: string
}

export function useAuth() {
  const user = useState<User | null>('user', () => null)
  const token = useCookie('token')

  async function login(email: string, password: string) {
    const response = await $fetch<{ token: string }>('/api/login', { method: 'POST', body: { email, password } })
    token.value = response.token
  }

  return { user, token, login }
}
TS
cat > "$f/nuxt.config.ts" <<'TS'
export default defineNuxtConfig({
  devtools: { enabled: true },
  css: ['~/assets/css/main.css'],
  runtimeConfig: { public: { apiBase: 'http://acme-backend.test' } },
})
TS
cp "$samples/sample.css" "$f/assets/css/main.css"
printf '{\n  "name": "acme-frontend",\n  "private": true,\n  "scripts": { "dev": "nuxt dev", "build": "nuxt build" },\n  "dependencies": { "nuxt": "^4.0.0", "vue": "^3.5.0" }\n}\n' > "$f/package.json"
printf '{\n  "extends": "./.nuxt/tsconfig.json"\n}\n' > "$f/tsconfig.json"
printf 'node_modules\n.nuxt\n.output\n' > "$f/.gitignore"
printf 'export default {}\n' > "$f/node_modules/vue/index.js"
publish "$f" acme-frontend

cat > "$dir/acme/.workspace.json" <<'JSON'
{
  "name": "acme",
  "branchPattern": "feature/{ticket}",
  "repos": {
    "backend": { "baseBranch": "main", "copy": [".env"] },
    "frontend": { "copy": [] }
  },
  "tickets": {
    "LOGIN-42": { "branch": "feature/LOGIN-42" }
  }
}
JSON

# ---- acme: a release branch on backend's origin that changes routes/api.php ------------------
# (LOGIN-42 has local changes in that file, so git refuses to switch to it there)
g -C "$b" switch -q -c release/1.0
printf "\nRoute::get('/version', fn () => '1.0');\n" >> "$b/routes/api.php"
g -C "$b" commit -q -am "Version route"
g -C "$b" push -q -u origin release/1.0
g -C "$b" switch -q main

# ---- acme: ticket LOGIN-42 (a worktree per repo) ------------------------------------------
t="$dir/acme/LOGIN-42"
mkdir -p "$t"
g -C "$b" worktree add -q -b feature/LOGIN-42 "$t/backend" main
g -C "$f" worktree add -q -b feature/LOGIN-42 "$t/frontend" main
cp "$b/.env" "$t/backend/.env"
# one commit that is not pushed
cat >> "$t/backend/app/Models/User.php" <<'PHP'

// TODO LOGIN-42: add last_login_at
PHP
g -C "$t/backend" commit -q -am "Note the last login"
# uncommitted: one modified file in backend, one new and one modified in frontend
cat > "$t/backend/routes/api.php" <<'PHP'
<?php

use App\Http\Controllers\LoginController;
use App\Http\Controllers\LogoutController;
use Illuminate\Support\Facades\Route;

Route::post('/login', [LoginController::class, 'store']);
Route::post('/logout', [LogoutController::class, 'destroy'])->middleware('auth:sanctum');
PHP
cat > "$t/frontend/pages/login.vue" <<'VUE'
<script setup lang="ts">
const { login } = useAuth()
const email = ref('')
const password = ref('')
</script>

<template>
  <form @submit.prevent="login(email, password)">
    <input v-model="email" type="email" placeholder="Email">
    <input v-model="password" type="password" placeholder="Password">
    <button type="submit">Login</button>
  </form>
</template>
VUE
printf '\n/* LOGIN-42 */\n.login-form { display: grid; gap: 8px; }\n' >> "$t/frontend/assets/css/main.css"

# ---- chat: single repo ----------------------------------------------------------------------
s="$dir/chat/main"
mkdir -p "$s/src/lib" "$s/docs"
cp "$samples/sample.ts" "$s/src/tickets.ts"
cp "$samples/sample.js" "$s/src/app.js"
cp "$samples/sample.html" "$s/index.html"
cp "$samples/sample.md" "$s/README.md"
printf 'export const add = (a: number, b: number): number => a + b\n' > "$s/src/lib/math.ts"
printf '{\n  "name": "chat",\n  "version": "1.0.0"\n}\n' > "$s/package.json"
printf '# Notes\n\nSingle-repo workspace.\n' > "$s/docs/notes.md"
publish "$s" chat
printf '{\n  "name": "chat",\n  "repos": { "chat": {} }\n}\n' > "$dir/chat/.workspace.json"
printf '\nexport const sub = (a: number, b: number): number => a - b\n' >> "$s/src/lib/math.ts"

# ---- twelve more workspaces, to fill the All workspaces list ---------------------------------
for name in crm-portal dienstrooster eindklant-api facturatie groothandel helpdesk intranet kassa \
  ledenadministratie magazijn planning-tool warehouse-scanner-app-with-a-long-name; do
  w="$dir/$name/main"
  mkdir -p "$w/src"
  printf '# %s\n\nA small workspace of the fixture.\n' "$name" > "$w/README.md"
  printf '<?php\n\nreturn "%s";\n' "$name" > "$w/src/index.php"
  printf '{\n  "name": "fixture/%s"\n}\n' "$name" > "$w/composer.json"
  publish "$w" "$name"
  printf '{\n  "name": "%s",\n  "repos": { "%s": {} }\n}\n' "$name" "$name" > "$dir/$name/.workspace.json"
done
# kassa: a ticket with one changed file, for the rail's hover card
g -C "$dir/kassa/main" worktree add -q -b feature/PAY-7 "$dir/kassa/PAY-7" main
printf '\n// PAY-7\n' >> "$dir/kassa/PAY-7/src/index.php"
python3 -I - "$dir/kassa/.workspace.json" <<'PY'
import json, sys
path = sys.argv[1]
config = json.load(open(path))
config["tickets"] = {"PAY-7": {"branch": "feature/PAY-7"}}
json.dump(config, open(path, "w"), indent=2)
PY

echo "$dir"
