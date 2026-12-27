{{- define "wrapt.fullname" -}}
{{- if contains "wrapt" .Release.Name -}}{{ .Release.Name | trunc 40 | trimSuffix "-" }}{{- else -}}{{ printf "%s-wrapt" .Release.Name | trunc 40 | trimSuffix "-" }}{{- end -}}
{{- end -}}

{{- define "wrapt.labels" -}}
app.kubernetes.io/name: wrapt
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end -}}

{{/* "https://wrapt.example.com" -> "wrapt.example.com" (a trailing slash and a port are kept off the host). */}}
{{- define "wrapt.host" -}}
{{- $a := required "address (the https URL of the app) is required" .Values.address -}}
{{- if not (hasPrefix "https://" $a) -}}{{- fail "address must start with https://" -}}{{- end -}}
{{- $a | trimPrefix "https://" | trimSuffix "/" -}}
{{- end -}}

{{- define "wrapt.address" -}}
{{- printf "https://%s" (include "wrapt.host" .) -}}
{{- end -}}

{{- define "wrapt.filesHost" -}}
{{- if .Values.filesAddress -}}
{{- if not (hasPrefix "https://" .Values.filesAddress) -}}{{- fail "filesAddress must start with https://" -}}{{- end -}}
{{- .Values.filesAddress | trimPrefix "https://" | trimSuffix "/" -}}
{{- else -}}
{{- printf "files.%s" (include "wrapt.host" .) -}}
{{- end -}}
{{- end -}}

{{- define "wrapt.filesAddress" -}}
{{- printf "https://%s" (include "wrapt.filesHost" .) -}}
{{- end -}}

{{- define "wrapt.image" -}}
{{- printf "%s:%s" .Values.image (default .Chart.AppVersion .Values.imageTag) -}}
{{- end -}}

{{- define "wrapt.webImage" -}}
{{- printf "%s:%s" .Values.webImage (default .Chart.AppVersion .Values.imageTag) -}}
{{- end -}}

{{/* The Secret that holds the database URLs the server and the migration read. */}}
{{- define "wrapt.databaseSecret" -}}
{{- if eq .Values.database.mode "external" -}}
{{- if .Values.database.existingSecret -}}{{ .Values.database.existingSecret }}{{- else -}}{{ include "wrapt.fullname" . }}-database{{- end -}}
{{- else -}}
{{ include "wrapt.fullname" . }}-keys
{{- end -}}
{{- end -}}

{{/* The two database URLs. In a cluster the passwords come from the keys Secret (explicit entries:
$(VAR) expansion needs them in `env`). */}}
{{- define "wrapt.dbEnv" -}}
{{- $full := include "wrapt.fullname" . -}}
{{- if eq .Values.database.mode "cluster" -}}
- name: WRAPT_PG_APP_PASSWORD
  valueFrom:
    secretKeyRef:
      name: {{ $full }}-keys
      key: WRAPT_PG_APP_PASSWORD
- name: WRAPT_PG_MIGRATOR_PASSWORD
  valueFrom:
    secretKeyRef:
      name: {{ $full }}-keys
      key: WRAPT_PG_MIGRATOR_PASSWORD
- name: WRAPT__DB__URL
  value: {{ printf "postgres://harness_app:$(WRAPT_PG_APP_PASSWORD)@%s-postgres:5432/%s" $full .Values.database.name | quote }}
- name: WRAPT__MIGRATOR__URL
  value: {{ printf "postgres://harness_migrator:$(WRAPT_PG_MIGRATOR_PASSWORD)@%s-postgres:5432/%s" $full .Values.database.name | quote }}
{{- else -}}
- name: WRAPT__DB__URL
  valueFrom:
    secretKeyRef:
      name: {{ include "wrapt.databaseSecret" . }}
      key: url
- name: WRAPT__MIGRATOR__URL
  valueFrom:
    secretKeyRef:
      name: {{ include "wrapt.databaseSecret" . }}
      key: migrator-url
{{- end -}}
{{- end -}}

{{- define "wrapt.originEnv" -}}
- name: WRAPT__IDENTITY__PUBLIC_ORIGIN
  value: {{ include "wrapt.address" . | quote }}
- name: WRAPT__HTTP__APP_ORIGIN
  value: {{ include "wrapt.address" . | quote }}
{{- end -}}
