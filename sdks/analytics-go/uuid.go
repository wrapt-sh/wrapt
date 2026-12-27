package analytics

import (
	"regexp"
	"strings"

	"github.com/google/uuid"
)

// newMessageID returns a UUIDv7 (ADR-0061: the client-generated event uuid).
// google/uuid keeps v7 ids monotonic within the process.
func newMessageID() string {
	id, err := uuid.NewV7()
	if err != nil {
		// NewV7 only fails when the system random source does; fall back to a
		// random v4 so a message never goes out without an id.
		return uuid.NewString()
	}
	return id.String()
}

// NewMessageID returns a fresh UUIDv7 string, for callers that need an id
// before handing a message to the SDK (the CLI queue does).
func NewMessageID() string { return newMessageID() }

var uuidRe = regexp.MustCompile(`^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$`)

// isUUID reports whether s is a canonical 8-4-4-4-12 UUID (no braces, no urn).
func isUUID(s string) bool { return len(s) == 36 && uuidRe.MatchString(s) }

func isUUIDv7(s string) bool {
	return isUUID(s) && s[14] == '7' && strings.ContainsRune("89abAB", rune(s[19]))
}
