{{/* OPA is identical for standalone, legacy, and blue/green server pods. */}}
{{- define "a2a-server.opaContainer" -}}
{{- if .Values.opa.enabled }}
- name: opa
  image: {{ .Values.opa.image.repository }}:{{ .Values.opa.image.tag }}
  imagePullPolicy: {{ .Values.opa.image.pullPolicy | default "IfNotPresent" }}
  args:
    - "run"
    - "--server"
    - "--addr=0.0.0.0:8181"
    - "--log-level={{ .Values.opa.logLevel | default "info" }}"
    - "--set=decision_logs.console=true"
    - "/policies"
  ports:
    - name: opa
      containerPort: 8181
      protocol: TCP
  livenessProbe:
    httpGet:
      path: /health
      port: 8181
    initialDelaySeconds: 5
    periodSeconds: 15
  readinessProbe:
    httpGet:
      path: /health
      port: 8181
    initialDelaySeconds: 3
    periodSeconds: 10
  resources:
    {{- toYaml .Values.opa.resources | nindent 4 }}
  volumeMounts:
    - name: opa-policies
      mountPath: /policies
      readOnly: true
{{- end }}
{{- end }}

{{- define "a2a-server.opaVolume" -}}
{{- if .Values.opa.enabled }}
- name: opa-policies
  configMap:
    name: {{ include "a2a-server.fullname" . }}-opa-policies
{{- end }}
{{- end }}
