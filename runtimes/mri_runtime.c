__attribute__((noreturn)) extern void __red_deopt(void);
extern long __red_call_helper(long helper_idx, long a, long b);

/* Ruby MRI 4.0 VALUE Physics:
 * - Fixnum: 63-bit signed integer packed as (n << 1) | 1
 * - QFALSE = 0x00, QNIL = 0x04, QTRUE = 0x14, QUNDEF = 0x24
 * - Truthiness: only QFALSE (0x00) and QNIL (0x04) are falsy; integer 0 is truthy!
 * - Arithmetic overflow or non-Fixnum inputs trigger __red_deopt() to host CRuby.
 */

long mri_const_int(long n) {
    return (long)((unsigned long)n << 1) | 1L;
}

long mri_const_bool(long b) {
    return b ? 0x14L : 0x00L;
}

long mri_const_null(void) {
    return 0x04L;
}

long mri_const_undef(void) {
    return 0x24L;
}

long mri_is_truthy(long v) {
    return (v & ~0x04L) != 0L ? 1L : 0L;
}

static inline long mri_unbox_fixnum(long v) {
    if ((v & 1L) == 0L) {
        __red_deopt();
    }
    return v >> 1;
}

static inline long mri_box_fixnum(long res) {
    long chk = (long)((unsigned long)res << 1) >> 1;
    if (chk != res) {
        __red_deopt();
    }
    return (long)((unsigned long)res << 1) | 1L;
}

long mri_add(long a, long b) {
    return mri_box_fixnum(mri_unbox_fixnum(a) + mri_unbox_fixnum(b));
}

long mri_sub(long a, long b) {
    return mri_box_fixnum(mri_unbox_fixnum(a) - mri_unbox_fixnum(b));
}

long mri_mul(long a, long b) {
    long ua = mri_unbox_fixnum(a);
    long ub = mri_unbox_fixnum(b);
    long ca = (long)((unsigned long)ua << 33) >> 33;
    long cb = (long)((unsigned long)ub << 33) >> 33;
    if (ca != ua || cb != ub) {
        __red_deopt();
    }
    return mri_box_fixnum(ua * ub);
}

long mri_lt(long a, long b) {
    return (mri_unbox_fixnum(a) < mri_unbox_fixnum(b)) ? 0x14L : 0x00L;
}

long mri_le(long a, long b) {
    return (mri_unbox_fixnum(a) <= mri_unbox_fixnum(b)) ? 0x14L : 0x00L;
}

long mri_gt(long a, long b) {
    return (mri_unbox_fixnum(a) > mri_unbox_fixnum(b)) ? 0x14L : 0x00L;
}

long mri_ge(long a, long b) {
    return (mri_unbox_fixnum(a) >= mri_unbox_fixnum(b)) ? 0x14L : 0x00L;
}

long mri_eq(long a, long b) {
    mri_unbox_fixnum(a);
    mri_unbox_fixnum(b);
    return (a == b) ? 0x14L : 0x00L;
}

long mri_neq(long a, long b) {
    mri_unbox_fixnum(a);
    mri_unbox_fixnum(b);
    return (a != b) ? 0x14L : 0x00L;
}
