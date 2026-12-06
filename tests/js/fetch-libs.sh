#!/bin/sh
# Download the third-party libraries used by tests/js/libs/*.html (from npm).
set -e
cd "$(dirname "$0")/libs" && mkdir -p lib && tmp=$(mktemp -d) && cd "$tmp"
for p in jquery@3.7.1 vue@3.4.38 alpinejs@3.14.1 htmx.org@1.9.12 react@18.3.1 react-dom@18.3.1 lodash@4.17.21; do npm pack "$p" --silent >/dev/null; done
for t in *.tgz; do mkdir -p "x_$t" && tar xzf "$t" -C "x_$t"; done
L="$OLDPWD/lib"
cp x_jquery*/package/dist/jquery.min.js "$L/"; cp x_vue*/package/dist/vue.global.prod.js "$L/"
cp x_alpinejs*/package/dist/cdn.min.js "$L/alpine.min.js"; cp x_htmx*/package/dist/htmx.min.js "$L/"
cp x_react-18*/package/umd/react.production.min.js "$L/"; cp x_react-dom*/package/umd/react-dom.production.min.js "$L/"
cp x_lodash*/package/lodash.min.js "$L/"
rm -rf "$tmp"; echo "libraries in $L"
