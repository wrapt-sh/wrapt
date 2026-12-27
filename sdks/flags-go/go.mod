module github.com/wrapt-sh/flags-go

go 1.25

require (
	github.com/google/uuid v1.6.0
	github.com/wrapt-sh/analytics-go v0.0.0-00010101000000-000000000000
)

require github.com/segmentio/analytics-go/v3 v3.4.0 // indirect

replace github.com/wrapt-sh/analytics-go => ../analytics-go
