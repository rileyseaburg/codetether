{{/* Public verification keys are provisioned out-of-band; never fetch from token URLs. */}}
{{- define "a2a-server.nativeIdentityEnv" -}}
- name: OPA_ADDR
  value: "127.0.0.1:8181"
- name: CODETETHER_POLICY_DATA_FILE
  value: "/app/policies/data.json"
- name: KEYCLOAK_ISSUER
  value: {{ .Values.keycloak.issuer | quote }}
- name: KEYCLOAK_REALM
  value: {{ .Values.keycloak.realm | quote }}
- name: KEYCLOAK_AUDIENCE
  value: {{ .Values.nativeIdentity.keycloak.audience | default .Values.keycloak.clientId | quote }}
{{- if .Values.nativeIdentity.keycloak.existingSecret }}
{{- $deadline := required "nativeIdentity.keycloak.validUntil is required for mounted JWKS" .Values.nativeIdentity.keycloak.validUntil | toString }}
{{- if not (regexMatch "^[1-9][0-9]*$" $deadline) }}{{ fail "nativeIdentity.keycloak.validUntil must be positive UTC epoch seconds" }}{{ end }}
- name: CODETETHER_JWKS_FILE
  value: "/var/run/codetether-keycloak/jwks.json"
- name: CODETETHER_JWKS_VALID_UNTIL
  value: {{ $deadline | quote }}
{{- end }}
{{- if .Values.nativeIdentity.spiffe.existingSecret }}
{{- if not .Values.spiffe.enabled }}{{ fail "spiffe.enabled is required for a native SPIFFE bundle" }}{{ end }}
{{- $deadline := required "nativeIdentity.spiffe.validUntil is required for mounted bundle" .Values.nativeIdentity.spiffe.validUntil | toString }}
{{- if not (regexMatch "^[1-9][0-9]*$" $deadline) }}{{ fail "nativeIdentity.spiffe.validUntil must be positive UTC epoch seconds" }}{{ end }}
- name: SPIFFE_BUNDLE_FILE
  value: "/var/run/codetether-spiffe/bundle.json"
- name: SPIFFE_BUNDLE_VALID_UNTIL
  value: {{ $deadline | quote }}
{{- end }}
{{- end }}

{{- define "a2a-server.nativeIdentityMounts" -}}
{{- if .Values.nativeIdentity.keycloak.existingSecret }}
- name: native-keycloak-keys
  mountPath: /var/run/codetether-keycloak
  readOnly: true
{{- end }}
{{- if .Values.nativeIdentity.spiffe.existingSecret }}
- name: native-spiffe-keys
  mountPath: /var/run/codetether-spiffe
  readOnly: true
{{- end }}
{{- end }}

{{- define "a2a-server.nativeIdentityVolumes" -}}
{{- if .Values.nativeIdentity.keycloak.existingSecret }}
- name: native-keycloak-keys
  secret:
    secretName: {{ .Values.nativeIdentity.keycloak.existingSecret | quote }}
    items:
      - key: {{ .Values.nativeIdentity.keycloak.key | quote }}
        path: jwks.json
{{- end }}
{{- if .Values.nativeIdentity.spiffe.existingSecret }}
- name: native-spiffe-keys
  secret:
    secretName: {{ .Values.nativeIdentity.spiffe.existingSecret | quote }}
    items:
      - key: {{ .Values.nativeIdentity.spiffe.key | quote }}
        path: bundle.json
{{- end }}
{{- end }}
