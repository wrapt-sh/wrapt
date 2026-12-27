package growthbook

import "github.com/wrapt-sh/flags-go/internal/growthbook/internal/condition"

type ParentCondition struct {
	Id        string         `json:"id"`
	Condition condition.Base `json:"condition"`
	Gate      bool           `json:"gate"`
}
