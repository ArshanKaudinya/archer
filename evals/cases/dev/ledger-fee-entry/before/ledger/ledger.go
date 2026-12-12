package ledger

import (
	"context"
	"database/sql"
)

type Ledger struct {
	DB *sql.DB
}

// Deposit adds cents to an account.
func (l *Ledger) Deposit(ctx context.Context, accountID, cents int64) error {
	tx, err := l.DB.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	if err := post(ctx, tx, accountID, cents, "deposit"); err != nil {
		return err
	}
	return tx.Commit()
}

func post(ctx context.Context, tx *sql.Tx, accountID, cents int64, kind string) error {
	if _, err := tx.ExecContext(ctx,
		`INSERT INTO entries (account_id, amount_cents, kind) VALUES (?, ?, ?)`,
		accountID, cents, kind); err != nil {
		return err
	}
	_, err := tx.ExecContext(ctx,
		`UPDATE accounts SET balance_cents = balance_cents + ? WHERE id = ?`, cents, accountID)
	return err
}
