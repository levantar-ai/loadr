#!/bin/sh
# Rebuilds buffer.js, node.js and html.js from npm. Run in an empty directory, then move
# the results here, keeping the header comments.
set -e
npm install --ignore-scripts buffer events util stream-browserify string_decoder \
  path-browserify assert querystring-es3 cheerio esbuild
node node_modules/esbuild/install.js
echo "module.exports = require('buffer/')" > b.js
npx esbuild b.js --bundle --minify --format=iife --global-name=B --outfile=buffer.js
cat > n.js <<'EOF'
exports.assert = require('assert/');
exports.events = require('events/');
exports.path = require('path-browserify');
exports.querystring = require('querystring-es3');
exports.stream = require('stream-browserify');
exports.string_decoder = require('string_decoder/');
exports.util = require('util/');
EOF
npx esbuild n.js --bundle --minify --format=cjs --external:buffer --alias:events=events/ \
  --alias:util=util/ --alias:stream=stream-browserify --alias:string_decoder=string_decoder/ \
  --define:global=globalThis --outfile=node.js
echo "module.exports = { load: require('cheerio/slim').load };" > h.js
npx esbuild h.js --bundle --minify --format=cjs --platform=neutral --main-fields=module,main \
  --conditions=import --outfile=html.js
