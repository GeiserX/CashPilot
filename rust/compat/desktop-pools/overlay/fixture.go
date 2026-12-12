// Added only to the disposable copy of the pinned Go store.
package store

import "database/sql"

func OpenPoolFixture(seed bool) (*Store, error) {
	db, err := sql.Open("sqlite", "cashpilot-desktop.db"+busyTimeoutDSN)
	if err != nil {
		return nil, err
	}
	db.SetMaxOpenConns(1)
	s := &Store{db: db}
	if seed {
		if err := s.migrate(); err != nil {
			_ = s.Close()
			return nil, err
		}
	}
	return s, nil
}
