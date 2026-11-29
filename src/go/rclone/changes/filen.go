package changes

// filen.go: Filen's change log is the account's event log, which names files and folders by UUID. The fork's filen backend answers the query (github.com/Santuzius/rclone, backend/filen/syncative.go); this turns its answer into the ItemLog the sync asks (changes.go).

import (
	"context"

	"github.com/rclone/rclone/backend/filen"
)

type filenLog struct{ f *filen.Fs }

func (l filenLog) ChangesRoot(ctx context.Context, dir string) (string, error) {
	return l.f.ChangesRoot(ctx, dir)
}

func (l filenLog) LatestItemEvent(ctx context.Context) (string, error) {
	return l.f.LatestItemEvent(ctx)
}

func (l filenLog) ItemChangesSince(ctx context.Context, event string) (ItemChanges, error) {
	next, relist, found, err := l.f.ItemChangesSince(ctx, event)
	if err != nil {
		return ItemChanges{}, err
	}
	items := make([]ItemChange, 0, len(found))
	for _, c := range found {
		items = append(items, ItemChange{
			ID:          c.ID,
			ParentID:    c.ParentID,
			Name:        c.Name,
			IsDir:       c.IsDir,
			ModTimeUnix: c.ModTime.Unix(),
			Gone:        c.Gone,
		})
	}
	return ItemChanges{Next: next, Relist: relist, Items: items}, nil
}
