/* The stat buffer written by the Bazzulto kernel (sys_fstat / sys_fstatat):
 * 128 bytes, st_size at offset 40. It differs from Linux AArch64 from
 * st_rdev onwards and is part of the frozen syscall ABI. */
struct kstat {
	dev_t st_dev;
	ino_t st_ino;
	mode_t st_mode;
	nlink_t st_nlink;
	uid_t st_uid;
	gid_t st_gid;
	dev_t st_rdev;
	off_t st_size;
	long st_blksize;
	blkcnt_t st_blocks;
	long __pad;
	long st_atime_sec;
	long st_atime_nsec;
	long st_mtime_sec;
	long st_mtime_nsec;
	long st_ctime_sec;
	long st_ctime_nsec;
	long __unused;
};
