{{- define "cashpilot.name" -}}
cashpilot-{{ .Release.Name }}
{{- end -}}

{{- define "cashpilot.selector" -}}
app.kubernetes.io/name: cashpilot
app.kubernetes.io/instance: {{ .Release.Name | quote }}
{{- end -}}
