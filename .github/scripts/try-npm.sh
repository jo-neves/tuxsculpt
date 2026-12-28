#!/usr/bin/env bash
# Publishes the npm packages in a folder to a registry on this computer, and starts tuxsculpt with
# npx as anyone would: npm then picks the package for this computer by itself.
set -euo pipefail

packages=$(cd "$1" && pwd)
folder=$(mktemp -d)
cd "$folder"
port=4873
registry=http://localhost:$port

cat > registry.yaml <<-END
	storage: ./storage
	max_body_size: 200mb
	packages:
	  # Nothing comes from the real registry, so what's missing here is noticed.
	  "**":
	    access: \$all
	    publish: \$all
	log: { type: stdout, format: pretty, level: warn }
END
# npm refuses to publish without a login, whatever the registry says.
cat > npmrc <<-END
	registry=$registry
	//localhost:$port/:_authToken=anyone
END

npm install --silent --no-save --prefix server verdaccio@6
node server/node_modules/verdaccio/bin/verdaccio --config registry.yaml --listen "$port" &
trap 'kill $!' EXIT
# Until the registry has started. curl waits twice as long after each failure.
curl --silent --show-error --fail --output /dev/null --retry 6 --retry-connrefused --retry-max-time 60 \
    "$registry/-/ping"

export NPM_CONFIG_USERCONFIG=$folder/npmrc NPM_CONFIG_CACHE=$folder/cache
for package in "$packages"/*.tgz; do
    npm publish --access public --tag latest "$package"
done
npx --yes tuxsculpt --version
# The exit code and the results have to get through.
code=0
npx --yes tuxsculpt explain nothing --json > result.json || code=$?
test "$code" = 2
node -e 'JSON.parse(require("node:fs").readFileSync("result.json")).problems[0].code'
