#!/bin/bash
# In the pod (as root): curl the API of `workcell serve` with the bearer token. The header file that
# start.sh made is 0600 and owned by the serve uid, so curl runs as uid 1002 and reads the header
# from the file: the token is on no command line and in no environment.
# Usage: apicurl.sh <curl arguments>
set +x
exec setpriv --reuid 1002 --regid 1002 --groups 1000 --inh-caps=-all -- \
  curl -H @/var/lib/wce2e/state/serve/api-auth.header "$@"
