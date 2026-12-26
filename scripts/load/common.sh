# Shared settings for load scripts. Override via environment.
: "${DOC2MD_URL:=http://127.0.0.1:4242}"
: "${DOC2MD_ACCESS_KEY:?set DOC2MD_ACCESS_KEY}"
: "${DURATION:=15s}"
: "${CONCURRENCY:=64}"
