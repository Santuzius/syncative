// Package rename renames a file or folder on a remote within its folder, also when the new name differs from the old one only in upper and lower case.
package rename

import (
	"context"
	"fmt"
	"path"

	"github.com/rclone/rclone/fs"
	"github.com/rclone/rclone/fs/operations"
	"github.com/rclone/rclone/fs/rc"
	"github.com/rclone/rclone/lib/random"
)

func init() {
	rc.Add(rc.Call{
		Path:  "syncative/rename",
		Fn:    rcRename,
		Title: "Rename a file or folder on a remote, also when only the case changes.",
		Help: `Parameters: fs (the remote, "name:"), srcRemote (the path now), dstRemote (the new path, in the same folder), isDir (whether it is a folder).

The item moves to a temporary name next to it first and from there to the new name, as a remote or file system that ignores case can take a rename to the same name in other case for no change at all (rename(2) on FAT under Linux keeps the old name). Server-side moves where the backend has them.`,
	})
}

func rcRename(ctx context.Context, in rc.Params) (rc.Params, error) {
	f, err := rc.GetFs(ctx, in)
	if err != nil {
		return nil, err
	}
	src, err := in.GetString("srcRemote")
	if err != nil {
		return nil, err
	}
	dst, err := in.GetString("dstRemote")
	if err != nil {
		return nil, err
	}
	isDir, _ := in.GetBool("isDir")
	return nil, Rename(ctx, f, src, dst, isDir)
}

// Rename moves `src` of `f` to `dst` through a temporary name. If the second step fails, the item goes back to `src`.
func Rename(ctx context.Context, f fs.Fs, src, dst string, isDir bool) error {
	tmp := path.Join(path.Dir(dst), "."+path.Base(dst)+".syncative-rename-"+random.String(8))
	if err := move(ctx, f, src, tmp, isDir); err != nil {
		return err
	}
	if err := move(ctx, f, tmp, dst, isDir); err != nil {
		if back := move(ctx, f, tmp, src, isDir); back != nil {
			return fmt.Errorf("%w; it is left as %q: %v", err, tmp, back)
		}
		return err
	}
	return nil
}

func move(ctx context.Context, f fs.Fs, src, dst string, isDir bool) error {
	if isDir {
		return operations.DirMove(ctx, f, src, dst)
	}
	obj, err := f.NewObject(ctx, src)
	if err != nil {
		return err
	}
	_, err = operations.Move(ctx, f, nil, dst, obj)
	return err
}
