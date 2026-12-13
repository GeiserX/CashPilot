// Compiled only in the temporary release tree as internal/compatkey.
package compatkey

// MasterKey keeps the released store's AES-GCM path without platform key access.
func MasterKey(string) ([]byte, error) {
	return make([]byte, 32), nil
}
