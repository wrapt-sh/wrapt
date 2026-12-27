package condition

import (
	"strings"

	"github.com/wrapt-sh/flags-go/internal/growthbook/internal/value"
)

type FieldCond struct {
	path []string
	cond Condition
}

func (c FieldCond) Eval(actual value.Value, groups SavedGroups, visited visitedGroups) bool {
	obj, ok := actual.(value.ObjValue)
	if !ok {
		return false
	}
	fieldValue := obj.Path(c.path...)
	return c.cond.Eval(fieldValue, groups, visited)
}

func NewFieldCond(pathStr string, cond Condition) FieldCond {
	path := strings.Split(pathStr, ".")
	return FieldCond{path, cond}
}
