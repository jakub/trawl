#!/usr/bin/env bash
set -euo pipefail

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)
chart="$repo_root/chart/trawl"
work_dir=$(mktemp -d)
trap 'rm -rf "$work_dir"' EXIT

render_only() {
  local template=$1
  shift
  helm template trawl "$chart" \
    --show-only "templates/${template}" \
    --set auth.database.existingSecret=fleet-db \
    --set storage.database.existingSecret=trawl-db \
    --set web.enabled=false \
    --set-string image.tag=source-render-test \
    "$@"
}

render() {
  render_only statefulset.yaml "$@"
}

web_origin="https://trawl.example.com"
web_enabled=(--set web.enabled=true --set-string "web.publicOrigins[0]=${web_origin}")

assert_render_fails() {
  local description=$1
  local expected=$2
  shift 2
  local stdout="$work_dir/fail.yaml"
  local stderr="$work_dir/fail.err"
  if "$@" >"$stdout" 2>"$stderr"; then
    echo "expected ${description} to fail the render" >&2
    exit 1
  fi
  if ! grep -Fq "$expected" "$stderr"; then
    echo "expected ${description} to fail naming '${expected}', got:" >&2
    cat "$stderr" >&2
    exit 1
  fi
}

assert_name_count() {
  local expected=$1
  local name=$2
  local manifest=$3
  local actual
  actual=$(grep -Ec "^[[:space:]]*(- )?name: ${name}$" "$manifest" || true)
  if [[ $actual -ne $expected ]]; then
    echo "expected ${expected} '${name}' mount/claim entries, found ${actual}" >&2
    exit 1
  fi
}

assert_followed_by() {
  local anchor=$1
  local expected=$2
  local manifest=$3
  local following
  following=$(grep -A1 -m1 -F -- "$anchor" "$manifest" | tail -n1)
  if [[ $following != *"$expected"* ]]; then
    echo "expected '${anchor}' to be followed by '${expected}', found '${following}'" >&2
    exit 1
  fi
}

assert_claim_template() {
  local name=$1
  local storage_class=$2
  local size=$3
  local manifest=$4
  if ! awk -v name="$name" -v storage_class="$storage_class" -v size="$size" '
    /^  volumeClaimTemplates:$/ { in_templates = 1; next }
    in_templates && /^  [[:alnum:]_][[:alnum:]_-]*:/ { exit }
    in_templates && /^    - metadata:$/ { in_claim = 0 }
    in_templates && $0 == "        name: " name { in_claim = 1; found_name = 1 }
    in_claim && $0 == "          - ReadWriteOnce" { found_mode = 1 }
    in_claim && $0 == "        storageClassName: \"" storage_class "\"" { found_class = 1 }
    in_claim && $0 == "            storage: " size { found_size = 1 }
    END { exit !(found_name && found_mode && found_class && found_size) }
  ' "$manifest"; then
    echo "expected volumeClaimTemplates entry '${name}' with ReadWriteOnce, storage class '${storage_class}', and size '${size}'" >&2
    exit 1
  fi
}

# Container and volume list entries share the same eight-space indent, so the
# scan ends at the next entry or at the next six-space key (containers: ->
# volumes:). Keys inside the securityContext sit two levels deeper, which is
# what tells them apart from the container's own sibling keys.
container_security_context() {
  local manifest=$1
  local container=$2
  awk -v want="        - name: ${container}" '
    $0 == want { inside = 1; in_sc = 0; next }
    inside && (/^        - name: / || /^      [^ ]/) { inside = 0; in_sc = 0 }
    inside && $0 == "          securityContext:" { in_sc = 1; next }
    in_sc && /^          [^ ]/ { in_sc = 0 }
    inside && in_sc { print }
  ' "$manifest"
}

# An empty capture is a failure, not a zero: a
# renamed container, or a `name:` that stops being the entry's first line,
# would otherwise make every `expected 0` assertion pass while reading nothing.
assert_security_context_lines() {
  local expected=$1
  local pattern=$2
  local manifest=$3
  local container=$4
  local block
  block=$(container_security_context "$manifest" "$container")
  if [[ -z $block ]]; then
    echo "no securityContext block found for container '${container}' in ${manifest}" >&2
    exit 1
  fi
  local actual
  actual=$(grep -Ec -- "$pattern" <<<"$block" || true)
  if [[ $actual -ne $expected ]]; then
    echo "expected ${expected} line(s) matching '${pattern}' in the ${container} securityContext, found ${actual}:" >&2
    echo "$block" >&2
    exit 1
  fi
}

env_secret_ref() {
  local manifest=$1
  local container=$2
  local var=$3
  awk -v want="        - name: ${container}" -v var="            - name: ${var}" '
    $0 == want { inside = 1; next }
    inside && (/^        - name: / || /^      [^ ]/) { inside = 0 }
    !inside { in_env = 0 }
    inside && $0 == "          env:" { in_env = 1; next }
    in_env && /^          [^ ]/ { in_env = 0 }
    !in_env { in_var = 0 }
    in_env && $0 == var { in_var = 1; next }
    in_var && /^            - / { in_var = 0 }
    in_var && /^                  name: / { name = $2 }
    in_var && /^                  key: / { key = $2 }
    END { if (name != "" || key != "") print name "/" key }
  ' "$manifest"
}

assert_env_secret_ref() {
  local expected=$1
  local manifest=$2
  local container=$3
  local var=$4
  local actual
  actual=$(env_secret_ref "$manifest" "$container" "$var")
  if [[ $actual != "$expected" ]]; then
    echo "expected ${container} ${var} to read '${expected:-nothing}', found '${actual:-nothing}'" >&2
    exit 1
  fi
}

assert_pod_seccomp_runtime_default() {
  local manifest=$1
  local block
  block=$(awk '
    $0 == "      securityContext:" { inside = 1; next }
    inside && /^      [^ ]/ { exit }
    inside { print }
  ' "$manifest")
  if [[ $block != *$'\n        seccompProfile:\n          type: RuntimeDefault'* ]]; then
    echo "expected the pod securityContext in ${manifest} to set seccompProfile.type RuntimeDefault:" >&2
    echo "$block" >&2
    exit 1
  fi
}

enabled="$work_dir/enabled.yaml"
render \
  --set persistence.enabled=true \
  --set crashDump.enabled=true \
  --set-string crashDump.mountPath=/var/lib/trawl/test-cores \
  --set crashDump.retain=7 \
  --set crashDump.storageClass=test-cores \
  --set crashDump.size=3Gi \
  >"$enabled"
assert_followed_by 'name: TRAWL_CRASH_DUMP_DIR' 'value: "/var/lib/trawl/test-cores"' "$enabled"
assert_followed_by 'name: TRAWL_CRASH_DUMP_RETAIN' 'value: "7"' "$enabled"
assert_followed_by '- name: cores' 'mountPath: "/var/lib/trawl/test-cores"' "$enabled"
assert_name_count 2 data "$enabled"
assert_name_count 2 cores "$enabled"
assert_claim_template cores test-cores 3Gi "$enabled"

data_claim="$work_dir/data-claim.yaml"
render --set persistence.enabled=true --set persistence.storageClass=test-data \
  --set persistence.size=7Gi >"$data_claim"
assert_name_count 2 data "$data_claim"
assert_claim_template data test-data 7Gi "$data_claim"

for web_cell in off on; do
  for crash_cell in off on; do
    for tls_cell in auto secret certManager; do
      cell=(--set "crashDump.enabled=$([[ $crash_cell == on ]] && echo true || echo false)")
      [[ $web_cell == on ]] && cell+=("${web_enabled[@]}")
      case $tls_cell in
        secret) cell+=(--set tls.mode=secret --set tls.secretName=matrix-tls \
          --set tls.upstreamServerName=api.example.com --set tls.upstreamCa=secret) ;;
        certManager) cell+=(--set tls.mode=certManager --set tls.certManager.issuerRef.name=matrix-ca \
          --set 'tls.certManager.dnsNames[0]=api.example.com' --set tls.upstreamCa=secret) ;;
      esac
      for refused in false null; do
        label="persistence.enabled=${refused} (web ${web_cell}, crashDump ${crash_cell}, tls ${tls_cell})"
        assert_render_fails "$label" 'persistence.enabled=false is unsupported' \
          render --set "persistence.enabled=${refused}" "${cell[@]}"
        if grep -Fq 'crashDump.enabled=true requires persistence.enabled=true' "$work_dir/fail.err"; then
          echo "expected ${label} not to name the old crashDump message, got:" >&2
          cat "$work_dir/fail.err" >&2
          exit 1
        fi
      done
      python3 "$chart/tests/data_wiring.py" --set persistence.enabled=true "${cell[@]}"
    done
  done
done

disabled="$work_dir/disabled.yaml"
render --set persistence.enabled=true --set crashDump.enabled=false >"$disabled"
if grep -Fq 'TRAWL_CRASH_DUMP_' "$disabled" || grep -Eq '^[[:space:]]*(- )?name: cores$' "$disabled"; then
  echo "crashDump.enabled=false rendered crash-dump environment or storage" >&2
  exit 1
fi

scratch_overlap_stderr="$work_dir/scratch-overlap.err"
scratch_overlap() {
  if render_only configmap.yaml --set persistence.enabled=true --set crashDump.enabled=true \
    "$@" >"$work_dir/scratch-overlap.yaml" 2>"$scratch_overlap_stderr"; then
    echo "expected crashDump.mountPath overlapping query scratch to fail: $*" >&2
    exit 1
  fi
  for key in config.server.queryScratchDir crashDump.mountPath; do
    if ! grep -Fq -- "$key" "$scratch_overlap_stderr"; then
      echo "expected the scratch overlap failure to name ${key}, found: $(cat "$scratch_overlap_stderr")" >&2
      exit 1
    fi
  done
}
scratch_overlap --set-string crashDump.mountPath=/var/lib/trawl/data.query-scratch
scratch_overlap --set-string config.server.queryScratchDir=/var/lib/trawl/cores/scratch
scratch_overlap --set-string config.server.queryScratchDir=/var/lib/trawl/scratch \
  --set-string crashDump.mountPath=/var/lib/trawl/scratch/cores
render_only configmap.yaml --set persistence.enabled=true --set crashDump.enabled=true \
  --set-string crashDump.mountPath=/var/lib/trawl/data.query-scratch-cores >"$work_dir/scratch-beside.yaml"

results_default="$work_dir/results-default.yaml"
render_only configmap.yaml >"$results_default"
if grep -Eq '^[[:space:]]*results_dir' "$results_default" \
  || grep -Fq '[capture]' "$results_default"; then
  echo "the default render carried results_dir or a [capture] table" >&2
  exit 1
fi

results_set="$work_dir/results-set.yaml"
render_only configmap.yaml --set-string config.server.resultsDir=/var/lib/trawl/results/ >"$results_set"
grep -Fxq '    results_dir = "/var/lib/trawl/results"' "$results_set"

if grep -Eq '^[[:space:]]*link_origin' "$results_default"; then
  echo "the default render carried link_origin" >&2
  exit 1
fi
link_set="$work_dir/link-origin-set.yaml"
render_only configmap.yaml --set-string config.server.linkOrigin=https://trawl.example.com >"$link_set"
grep -Fxq '    link_origin = "https://trawl.example.com"' "$link_set"

capture_set="$work_dir/capture-set.yaml"
render_only configmap.yaml --set config.capture.ttl_secs=3600 \
  --set-string config.capture.per_key_bytes=128MiB >"$capture_set"
grep -Fxq '    [capture]' "$capture_set"
grep -Fxq '    per_key_bytes = "128MiB"' "$capture_set"
grep -Fxq '    ttl_secs = 3600' "$capture_set"
capture_lines=$(sed -n '/^    \[capture\]$/,/^$/p' "$capture_set" | grep -c ' = ' || true)
if [[ $capture_lines -ne 2 ]]; then
  echo "expected the [capture] table to carry exactly 2 keys, found ${capture_lines}" >&2
  exit 1
fi

if grep -Fxq '    [investigation]' "$results_default"; then
  echo "the default render carried an [investigation] table" >&2
  exit 1
fi
investigation_set="$work_dir/investigation-set.yaml"
render_only configmap.yaml --set config.investigation.evidence_idle_secs=1209600 \
  --set-string config.investigation.evidence_installation_bytes=2GiB >"$investigation_set"
grep -Fxq '    [investigation]' "$investigation_set"
grep -Fxq '    evidence_idle_secs = 1209600' "$investigation_set"
grep -Fxq '    evidence_installation_bytes = "2GiB"' "$investigation_set"
investigation_lines=$(sed -n '/^    \[investigation\]$/,/^$/p' "$investigation_set" | grep -c ' = ' || true)
if [[ $investigation_lines -ne 2 ]]; then
  echo "expected the [investigation] table to carry exactly 2 keys, found ${investigation_lines}" >&2
  exit 1
fi

assert_render_fails "resultsDir off the data mount" \
  "config.server.resultsDir must be an absolute path below /var/lib/trawl" \
  render_only configmap.yaml --set-string config.server.resultsDir=/tmp/results
assert_render_fails "an empty resultsDir with data.path off the data mount" \
  "so trawld's default results directory <data.path>.results would sit off the data volume" \
  render_only configmap.yaml --set-string config.data.path=/data/trawl \
  --set-string config.server.queryScratchDir=/var/lib/trawl/scratch
results_overlap() {
  assert_render_fails "resultsDir $1 against scratch $2" \
    "must not be at, under, or above the query scratch directory" \
    render_only configmap.yaml --set-string "config.server.resultsDir=$1" \
    --set-string "config.server.queryScratchDir=$2"
}
results_overlap /var/lib/trawl/shared /var/lib/trawl/shared
results_overlap /var/lib/trawl/shared/results /var/lib/trawl/shared
results_overlap /var/lib/trawl/shared /var/lib/trawl/shared/scratch
assert_render_fails "scratch above the default results directory" \
  "must not be at, under, or above the query scratch directory" \
  render_only configmap.yaml --set-string config.server.queryScratchDir=/var/lib/trawl/data.results
assert_render_fails "a crash-dump mount at the results directory" \
  "must not be at, under, or above the results directory" \
  render_only configmap.yaml --set persistence.enabled=true --set crashDump.enabled=true \
  --set-string crashDump.mountPath=/var/lib/trawl/data.results
render_only configmap.yaml --set-string config.server.resultsDir=/var/lib/trawl/data.results-aside \
  >"$work_dir/results-beside.yaml"

security_enabled="$work_dir/security-enabled.yaml"
render "${web_enabled[@]}" \
  --set persistence.enabled=true \
  --set crashDump.enabled=true \
  >"$security_enabled"
assert_security_context_lines 1 '^ +allowPrivilegeEscalation: false$' \
  "$security_enabled" trawld
assert_security_context_lines 0 '^ +allowPrivilegeEscalation: true$' \
  "$security_enabled" trawld
assert_security_context_lines 1 '^ +- SYS_PTRACE$' "$security_enabled" trawld
assert_pod_seccomp_runtime_default "$security_enabled"
for sidecar in init-auth init-tls-dir trawl-web; do
  assert_security_context_lines 1 '^ +allowPrivilegeEscalation: false$' \
    "$security_enabled" "$sidecar"
  assert_security_context_lines 0 '^ +- SYS_PTRACE$' "$security_enabled" "$sidecar"
done

security_disabled="$work_dir/security-disabled.yaml"
render "${web_enabled[@]}" \
  --set persistence.enabled=true \
  --set crashDump.enabled=false \
  >"$security_disabled"
assert_security_context_lines 1 '^ +allowPrivilegeEscalation: false$' \
  "$security_disabled" trawld
assert_security_context_lines 0 '^ +allowPrivilegeEscalation: true$' \
  "$security_disabled" trawld
assert_security_context_lines 0 '^ +- SYS_PTRACE$' "$security_disabled" trawld
assert_pod_seccomp_runtime_default "$security_disabled"

security_operator_caps="$work_dir/security-operator-caps.yaml"
render "${web_enabled[@]}" \
  --set persistence.enabled=true \
  --set crashDump.enabled=true \
  --set-string 'securityContext.capabilities.add[0]=NET_BIND_SERVICE' \
  >"$security_operator_caps"
assert_security_context_lines 1 '^ +- NET_BIND_SERVICE$' \
  "$security_operator_caps" trawld
assert_security_context_lines 1 '^ +- SYS_PTRACE$' "$security_operator_caps" trawld
assert_security_context_lines 1 '^ +allowPrivilegeEscalation: false$' \
  "$security_operator_caps" trawld

assert_render_fails "web.enabled with an empty publicOrigins" \
  "web.enabled=true requires web.publicOrigins" \
  render --set web.enabled=true

assert_render_fails "an ingress host without publicOrigins" \
  "web.enabled=true requires web.publicOrigins" \
  render --set web.enabled=true --set ingress.enabled=true \
  --set-string 'ingress.hosts[0].host=trawl.example.com' \
  --set-string 'ingress.hosts[0].paths[0].path=/' \
  --set-string 'ingress.hosts[0].paths[0].pathType=Prefix'

origins_config="$work_dir/origins-config.yaml"
render_only configmap.yaml "${web_enabled[@]}" \
  --set-string 'web.publicOrigins[1]=http://localhost:8090' >"$origins_config"
if ! grep -Fq "public_origins = [\"${web_origin}\", \"http://localhost:8090\"]" "$origins_config"; then
  echo "expected the rendered [web] block to carry both configured origins" >&2
  exit 1
fi

origins_sts="$work_dir/origins-sts.yaml"
render "${web_enabled[@]}" \
  --set-string 'web.publicOrigins[1]=http://localhost:8090' >"$origins_sts"
assert_followed_by 'name: FLEET_SESSION_PUBLIC_ORIGINS' \
  "value: \"${web_origin},http://localhost:8090\"" "$origins_sts"

for case in default custom no-init-auth; do
  dsn="$work_dir/dsn-${case}.yaml"
  key=DATABASE_URL
  extra=()
  case $case in
    custom) key=fleet-dsn; extra=(--set-string auth.database.existingSecretKey=fleet-dsn) ;;
    no-init-auth) extra=(--set initAuth.enabled=false) ;;
  esac
  render "${web_enabled[@]}" "${extra[@]}" >"$dsn"
  assert_env_secret_ref "fleet-db/${key}" "$dsn" trawld FLEET_DATABASE_URL
  assert_env_secret_ref "fleet-db/${key}" "$dsn" trawld DATABASE_URL
  assert_env_secret_ref "" "$dsn" trawl-web FLEET_DATABASE_URL
  assert_env_secret_ref "" "$dsn" trawl-web DATABASE_URL
  if [[ $case == no-init-auth ]]; then
    assert_name_count 0 init-auth "$dsn"
  else
    assert_env_secret_ref "fleet-db/${key}" "$dsn" init-auth DATABASE_URL
  fi
done

# A backendRef port is a number, not a Service port name, so the route must
# carry the same number service.yaml publishes for the chosen backend.
assert_route_port() {
  local expected=$1
  shift
  local route="$work_dir/route.yaml"
  render_only httproute.yaml --set httpRoute.enabled=true "$@" >"$route"
  local ports
  ports=$(grep -E '^ +port: ' "$route" | sed -E 's/^ +port: //')
  if [[ $ports != "$expected" ]]; then
    echo "expected the HTTPRoute backendRef port ${expected}, found '${ports}'" >&2
    cat "$route" >&2
    exit 1
  fi
}
assert_route_port 8090 "${web_enabled[@]}"
assert_route_port 9090 "${web_enabled[@]}" --set service.webPort=9090
assert_route_port 8090 "${web_enabled[@]}" --set httpRoute.backend=web
assert_route_port 5514 --set httpRoute.backend=trawld
assert_route_port 9443 "${web_enabled[@]}" --set httpRoute.backend=trawld --set service.port=9443

assert_render_fails "httpRoute.backend=web without the web sidecar" \
  'httpRoute.backend=web requires web.enabled=true' \
  render_only httproute.yaml --set httpRoute.enabled=true
assert_render_fails "an unknown httpRoute.backend" \
  'must be one of' \
  render_only httproute.yaml "${web_enabled[@]}" --set httpRoute.enabled=true \
  --set httpRoute.backend=api
assert_render_fails "an unknown httpRoute.backend without schema validation" \
  'httpRoute.backend=api is not supported; set it to "web" or "trawld"' \
  render_only httproute.yaml "${web_enabled[@]}" --set httpRoute.enabled=true \
  --set httpRoute.backend=api --skip-schema-validation

# A values file, because --set splits dotted
# and colon keys. default_timezone must land in [syslog] itself, before
# any [syslog.*] subtable, so parse the rendered TOML as well as grep it.
syslog_zones_values="$work_dir/syslog-zones-values.yaml"
cat >"$syslog_zones_values" <<'EOF'
config:
  syslog:
    enabled: true
    defaultTimezone: America/Chicago
    sourceServiceMap:
      "10.0.0.1": unifi-gateway
    senderTimezones:
      "10.0.0.1": "+05:30"
      "2001:db8::1": Europe/Warsaw
EOF
syslog_zones_config="$work_dir/syslog-zones-config.yaml"
render_only configmap.yaml -f "$syslog_zones_values" >"$syslog_zones_config"
for line in 'default_timezone = "America/Chicago"' '[syslog.sender_timezones]' \
  '"2001:db8::1" = "Europe/Warsaw"' '"10.0.0.1" = "+05:30"'; do
  if ! grep -Fq -- "$line" "$syslog_zones_config"; then
    echo "expected the rendered [syslog] block to carry '${line}'" >&2
    exit 1
  fi
done
python3 - "$syslog_zones_config" <<'EOF'
import sys
import tomllib

lines = open(sys.argv[1]).read().splitlines()
start = lines.index("  trawld.toml: |") + 1
body = []
for line in lines[start:]:
    if line and not line.startswith("    "):
        break
    body.append(line[4:])
syslog = tomllib.loads("\n".join(body))["syslog"]
expected = {
    "default_timezone": "America/Chicago",
    "sender_timezones": {"10.0.0.1": "+05:30", "2001:db8::1": "Europe/Warsaw"},
    "source_service_map": {"10.0.0.1": "unifi-gateway"},
}
for key, value in expected.items():
    if syslog.get(key) != value:
        sys.exit(f"expected syslog.{key} = {value!r}, parsed {syslog.get(key)!r}")
EOF

syslog_default_config="$work_dir/syslog-default-config.yaml"
render_only configmap.yaml --set config.syslog.enabled=true >"$syslog_default_config"
if grep -Eq 'default_timezone|sender_timezones' "$syslog_default_config"; then
  echo "expected unset syslog zones to render no zone keys" >&2
  exit 1
fi

sizing="$work_dir/sizing.yaml"
render "${web_enabled[@]}" >"$sizing"
if ! grep -Eq '^      terminationGracePeriodSeconds: 60$' "$sizing"; then
  echo "expected the default drain to render terminationGracePeriodSeconds: 60" >&2
  exit 1
fi
render --set config.server.shutdownDrainSecs=90 >"$work_dir/raised-drain.yaml"
if ! grep -Eq '^      terminationGracePeriodSeconds: 120$' "$work_dir/raised-drain.yaml"; then
  echo "expected a 90 s drain to render terminationGracePeriodSeconds: 120" >&2
  exit 1
fi
startup=$(sed -n '/startupProbe:/,/livenessProbe:/p' "$sizing")
for line in 'failureThreshold: 60' 'periodSeconds: 5' 'timeoutSeconds: 5'; do
  if [[ $startup != *"$line"* ]]; then
    echo "expected the trawld startupProbe to carry '${line}', found: ${startup}" >&2
    exit 1
  fi
done
for limit in 'memory: 8Gi' 'memory: 512Mi'; do
  if ! grep -Fq -- "$limit" "$sizing"; then
    echo "expected the rendered pod to carry the limit '${limit}'" >&2
    exit 1
  fi
done
sizing_config="$work_dir/sizing-config.yaml"
render_only configmap.yaml >"$sizing_config"
for line in 'query_spill_max_bytes = "4GiB"' 'query_memory_limit = "2GiB"' \
  'query_threads = 4' 'min_free_disk_bytes = "6GiB"' 'compaction_memory_limit = "1GiB"'; do
  if ! grep -Fq -- "$line" "$sizing_config"; then
    echo "expected the rendered trawld.toml to carry '${line}'" >&2
    exit 1
  fi
done

# Report retention knobs render only as the exact whole numbers trawld
# accepts: max_runs_per_schedule 1..=u64::MAX, report_retention_days
# 1..=36500. Anything else fails the render, including a value a cast
# would wrap to 0, round down or turn a bool into.
for value in 0 true; do
  assert_render_fails "maxRunsPerSchedule=${value}" "config.scheduler.maxRunsPerSchedule" \
    render_only configmap.yaml --set "config.scheduler.maxRunsPerSchedule=${value}"
done
for value in 18446744073709551616 007; do
  assert_render_fails "maxRunsPerSchedule=${value} (string)" "config.scheduler.maxRunsPerSchedule" \
    render_only configmap.yaml --set-string "config.scheduler.maxRunsPerSchedule=${value}"
done
for value in 0 36501 true; do
  assert_render_fails "reportRetentionDays=${value}" "config.scheduler.reportRetentionDays" \
    render_only configmap.yaml --set "config.scheduler.reportRetentionDays=${value}"
done
fractional_runs="$work_dir/fractional-runs.yaml"
printf 'config:\n  scheduler:\n    maxRunsPerSchedule: 1.9\n' >"$fractional_runs"
assert_render_fails "maxRunsPerSchedule: 1.9" "config.scheduler.maxRunsPerSchedule" \
  render_only configmap.yaml -f "$fractional_runs"
fractional_days="$work_dir/fractional-days.yaml"
printf 'config:\n  scheduler:\n    reportRetentionDays: 36500.9\n' >"$fractional_days"
assert_render_fails "reportRetentionDays: 36500.9" "config.scheduler.reportRetentionDays" \
  render_only configmap.yaml -f "$fractional_days"

assert_retention_renders() {
  local max_runs=$1
  local retention_days=$2
  shift 2
  local rendered="$work_dir/retention.yaml"
  render_only configmap.yaml "$@" >"$rendered"
  for line in "max_runs_per_schedule = ${max_runs}" "report_retention_days = ${retention_days}"; do
    if ! grep -Eq -- "^ *${line}\$" "$rendered"; then
      echo "expected the rendered trawld.toml to carry '${line}' for: $*" >&2
      exit 1
    fi
  done
}
assert_retention_renders 100 30
assert_retention_renders 1 36500 --set config.scheduler.maxRunsPerSchedule=1 \
  --set config.scheduler.reportRetentionDays=36500
assert_retention_renders 18446744073709551615 30 \
  --set-string config.scheduler.maxRunsPerSchedule=18446744073709551615
assert_retention_renders 9223372036854775808 30 \
  --set config.scheduler.maxRunsPerSchedule=9223372036854775808
# A values-file number reaches the chart as a float64: 2^53 - 1 is the
# largest one that is exact, and 2^53 could be 2^53 + 1 rounded.
exact_runs="$work_dir/exact-runs.yaml"
printf 'config:\n  scheduler:\n    maxRunsPerSchedule: 9007199254740991\n' >"$exact_runs"
assert_retention_renders 9007199254740991 30 -f "$exact_runs"
inexact_runs="$work_dir/inexact-runs.yaml"
printf 'config:\n  scheduler:\n    maxRunsPerSchedule: 9007199254740992\n' >"$inexact_runs"
assert_render_fails "maxRunsPerSchedule: 9007199254740992" "config.scheduler.maxRunsPerSchedule" \
  render_only configmap.yaml -f "$inexact_runs"

ports="$work_dir/ports.yaml"
render "${web_enabled[@]}" --set config.syslog.enabled=true \
  --set-string config.server.httpAddr=0.0.0.0:6000 \
  --set-string web.bindAddr=0.0.0.0:9000 \
  --set-string config.syslog.udpAddr=0.0.0.0:5140 \
  --set-string config.syslog.tcpAddr=0.0.0.0:6514 >"$ports"
for pair in https:6000 web:9000 syslog-udp:5140 syslog-tcp:6514; do
  assert_followed_by "- name: ${pair%%:*}" "containerPort: ${pair#*:}" "$ports"
done
assert_render_fails "an httpAddr with no port" "config.server.httpAddr must end in :<port>" \
  render --set-string config.server.httpAddr=localhost

# ADR-0072: the MCP listener renders nothing unless web.mcp.enabled, and its
# port goes on its own ClusterIP Service unless exposeOnMainService.
mcp_hosts=(--set-string "web.mcp.allowedHosts[0]=trawl-mcp.trawl.svc.cluster.local"
  --set-string "web.mcp.allowedHosts[1]=trawl.example.com:8091")
mcp_enabled=("${web_enabled[@]}" --set web.mcp.enabled=true "${mcp_hosts[@]}")
render_all() {
  helm template trawl "$chart" \
    --set auth.database.existingSecret=fleet-db \
    --set storage.database.existingSecret=trawl-db \
    --set-string image.tag=source-render-test \
    "$@"
}
assert_grep() {
  local count=$1 pattern=$2 manifest=$3 actual
  actual=$(grep -Ec -- "$pattern" "$manifest" || true)
  if [[ $actual -ne $count ]]; then
    echo "expected ${count} lines matching '${pattern}' in ${manifest##*/}, found ${actual}" >&2
    exit 1
  fi
}

mcp_off="$work_dir/mcp-off.yaml"
render_all "${web_enabled[@]}" "${mcp_hosts[@]}" >"$mcp_off"
assert_grep 0 'mcp' "$mcp_off"

mcp_on="$work_dir/mcp-on.yaml"
render_all "${mcp_enabled[@]}" >"$mcp_on"
assert_grep 1 '^# Source: trawl/templates/service-mcp.yaml$' "$mcp_on"
assert_grep 1 '^  name: trawl-mcp$' "$mcp_on"
assert_grep 1 '^    \[web\.mcp\]$' "$mcp_on"
assert_grep 1 '^    bind_addr = "0\.0\.0\.0:8091"$' "$mcp_on"
assert_grep 1 '^    allowed_hosts = \["trawl-mcp\.trawl\.svc\.cluster\.local", "trawl\.example\.com:8091"\]$' "$mcp_on"
assert_grep 1 '^    tool_timeout_secs = 50$' "$mcp_on"
assert_grep 1 '^    timezone = "UTC"$' "$mcp_on"
mcp_pod="$work_dir/mcp-pod.yaml"
render "${mcp_enabled[@]}" --set web.enabled=true >"$mcp_pod"
assert_followed_by '- name: mcp' 'containerPort: 8091' "$mcp_pod"
mcp_service="$work_dir/mcp-service.yaml"
render_only service-mcp.yaml "${mcp_enabled[@]}" --set web.enabled=true >"$mcp_service"
assert_grep 1 '^  type: ClusterIP$' "$mcp_service"
assert_followed_by '- name: mcp' 'port: 8091' "$mcp_service"
# Long release names with a common prefix still need distinct Services.
base=$(printf 'x%.0s' {1..59})
for suffix in '' a b -mcp; do
  render_only service-mcp.yaml "${mcp_enabled[@]}" --set-string "fullnameOverride=$base$suffix" >"$mcp_service"
  name=$(sed -n 's/^  name: //p' "$mcp_service")
  [[ ${#name} -le 63 && $name == *-mcp && $name != "$base$suffix" ]] || {
    echo "invalid or conflicting MCP Service name: $name" >&2
    exit 1
  }
  case "$suffix" in
    '') [[ $name == "$base-mcp" ]] ;;
    a) first=$name ;;
    b) [[ $name != "$first" ]] ;;
  esac
done
main_service="$work_dir/main-service.yaml"
render_only service.yaml "${mcp_enabled[@]}" --set web.enabled=true \
  --set service.type=LoadBalancer >"$main_service"
assert_grep 0 'mcp' "$main_service"

mcp_main="$work_dir/mcp-main.yaml"
render_all "${mcp_enabled[@]}" --set web.mcp.exposeOnMainService=true \
  --set web.mcp.port=9191 --set web.mcp.toolTimeoutSecs=59 \
  --set-string web.mcp.timezone=+02:00 >"$mcp_main"
assert_grep 0 'service-mcp.yaml' "$mcp_main"
assert_grep 0 '^  name: trawl-mcp$' "$mcp_main"
assert_grep 1 '^    bind_addr = "0\.0\.0\.0:9191"$' "$mcp_main"
assert_grep 1 '^    tool_timeout_secs = 59$' "$mcp_main"
assert_grep 1 '^    timezone = "\+02:00"$' "$mcp_main"
main_service="$work_dir/main-service-mcp.yaml"
render_only service.yaml "${mcp_enabled[@]}" --set web.enabled=true \
  --set web.mcp.exposeOnMainService=true --set web.mcp.port=9191 >"$main_service"
assert_followed_by '- name: mcp' 'port: 9191' "$main_service"

assert_render_fails "web.mcp.enabled without allowedHosts" "web.mcp.allowedHosts" \
  render_all "${web_enabled[@]}" --set web.mcp.enabled=true
assert_render_fails "web.mcp.enabled without the web sidecar" "requires web.enabled=true" \
  render_all --set web.enabled=false --set web.mcp.enabled=true "${mcp_hosts[@]}"
# Both containers load the same TOML. Stop a bad sidecar setting before rollout.
assert_render_fails "MCP URL instead of a Host" 'web.mcp.allowedHosts[1]' \
  render_all "${mcp_enabled[@]}" --set-string 'web.mcp.allowedHosts[1]=https://mcp.example.com'
assert_render_fails "MCP IANA zone" "web.mcp.timezone" \
  render_all "${mcp_enabled[@]}" --set-string web.mcp.timezone=Europe/Warsaw
assert_render_fails "MCP hosts must be a list" "web.mcp.allowedHosts" \
  render_all "${web_enabled[@]}" --set web.mcp.enabled=true --set-string web.mcp.allowedHosts=localhost
assert_render_fails "MCP host must be a string" 'web.mcp.allowedHosts[0]' \
  render_all "${web_enabled[@]}" --set web.mcp.enabled=true --set 'web.mcp.allowedHosts[0]=123'
assert_render_fails "MCP timezone must be a string" "web.mcp.timezone" \
  render_all "${mcp_enabled[@]}" --set web.mcp.timezone=true
for timeout in 0 60; do
  assert_render_fails "web.mcp.toolTimeoutSecs=${timeout}" "web.mcp.toolTimeoutSecs" \
    render_all "${mcp_enabled[@]}" --set "web.mcp.toolTimeoutSecs=${timeout}"
done
assert_render_fails "web.mcp.port on the web port" "web.mcp.port 8090 is already bound" \
  render_all "${mcp_enabled[@]}" --set web.mcp.port=8090
assert_render_fails "web.mcp.port on the API port" "web.mcp.port 5514 is already bound" \
  render_all "${mcp_enabled[@]}" --set web.mcp.port=5514
assert_render_fails "MCP and syslog TCP bind the same port" "config.syslog.tcpAddr" \
  render_all "${mcp_enabled[@]}" --set web.mcp.port=1514 --set config.syslog.enabled=true
assert_render_fails "syslog Service targets MCP even if TCP ingestion is off" "config.syslog.tcpAddr" \
  render_all "${mcp_enabled[@]}" --set web.mcp.port=1514 --set config.syslog.enabled=true \
  --set config.syslog.tcpEnabled=false --set service.syslog.enabled=true
# A UDP listener can share the same port number with TCP.
render_all "${mcp_enabled[@]}" --set web.mcp.port=1514 --set config.syslog.enabled=true \
  --set config.syslog.tcpEnabled=false >"$work_dir/mcp-udp.yaml"
for service_port in service.port service.webPort service.syslog.tcpPort; do
  # Independent Services may reuse a port. Two TCP ports on one Service must differ.
  service_args=(--set config.syslog.enabled=true --set service.syslog.enabled=true \
    --set "$service_port=8091")
  render_all "${mcp_enabled[@]}" "${service_args[@]}" >"$work_dir/mcp-separate.yaml"
  assert_render_fails "duplicate MCP port on main Service ($service_port)" "on the main Service" \
    render_all "${mcp_enabled[@]}" "${service_args[@]}" --set web.mcp.exposeOnMainService=true
done
assert_render_fails "web.mcp.port out of range" "web.mcp.port" \
  render_all "${mcp_enabled[@]}" --set web.mcp.port=65536

python3 "$chart/tests/image.py"
python3 "$chart/tests/notes.py"
python3 "$chart/tests/tls.py"
python3 "$chart/tests/pod_security.py"
python3 "$chart/tests/query_scratch.py"
python3 "$chart/tests/results_dir.py"
python3 "$chart/tests/wal_dir.py"
python3 "$chart/tests/link_origin.py"
python3 "$chart/tests/operational-alerts.py"

echo "helm render assertions passed"
