package analytics

import "encoding/json"

// Limits of protocol v1 (plan D2). The per-message limit equals the base
// library's own (32,000 bytes of serialised JSON), so a message we accept is
// never rejected by it.
const (
	// MaxMessageBytes is the serialised size above which a single message is
	// dropped and counted, never sent.
	MaxMessageBytes = 32000
	// MaxRequestBytes is the largest server request (the base library's limit).
	MaxRequestBytes = 500000
	// MaxBatchMessages is the largest number of messages in one request.
	MaxBatchMessages = 2500
)

// tooBig reports whether the message serialises to more than MaxMessageBytes.
func tooBig(msg any) bool {
	raw, err := json.Marshal(msg)
	return err != nil || len(raw) > MaxMessageBytes
}
