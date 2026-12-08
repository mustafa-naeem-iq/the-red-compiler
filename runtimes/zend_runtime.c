__attribute__((noreturn)) extern void __red_deopt(void);
extern long __red_call_helper(long helper_idx, long a, long b);

/* PHP Zend Engine Packed zval Physics:
 * - Low 4 bits = Zend type tag:
 *     0x0 = IS_UNDEF
 *     0x1 = IS_NULL
 *     0x2 = IS_FALSE
 *     0x3 = IS_TRUE
 *     0x4 = IS_LONG        (60-bit signed int payload = v >> 4)
 *     0x6 = IS_STR_NUMERIC (numeric string e.g. "5" or "0"; payload = parsed int >> 4)
 *     0x8 = IS_STRING      (non-numeric string e.g. "hello" or ""; payload 0 = "")
 * - Truthiness: null, false, int 0, "0", and "" are ALL falsy.
 * - Numeric coercion: IS_STR_NUMERIC coerces seamlessly in +, -, *, ==, <, etc.,
 *   while non-numeric IS_STRING triggers __red_deopt() to host Zend Engine.
 */

long zend_const_int(long n) {
    return (long)((unsigned long)n << 4) | 4L;
}

long zend_const_bool(long b) {
    return b ? 3L : 2L;
}

long zend_const_null(void) {
    return 1L;
}

long zend_const_undef(void) {
    return 0L;
}

long zend_is_truthy(long v) {
    long tag = v & 0xFL;
    if (tag == 0L || tag > 8L || tag == 5L || tag == 7L) {
        __red_deopt();
    }
    if (tag == 3L) {
        return 1L;
    }
    return (v >> 4) != 0L ? 1L : 0L;
}

static inline long zend_to_long_or_deopt(long v) {
    long tag = v & 0xFL;
    if (tag != 4L && tag != 6L) {
        __red_deopt();
    }
    return v >> 4;
}

static inline long zend_box_long(long res) {
    long chk = (long)((unsigned long)res << 4) >> 4;
    if (chk != res) {
        __red_deopt();
    }
    return (long)((unsigned long)res << 4) | 4L;
}

long zend_add(long a, long b) {
    return zend_box_long(zend_to_long_or_deopt(a) + zend_to_long_or_deopt(b));
}

long zend_sub(long a, long b) {
    return zend_box_long(zend_to_long_or_deopt(a) - zend_to_long_or_deopt(b));
}

long zend_mul(long a, long b) {
    long ua = zend_to_long_or_deopt(a);
    long ub = zend_to_long_or_deopt(b);
    long ca = (long)((unsigned long)ua << 35) >> 35;
    long cb = (long)((unsigned long)ub << 35) >> 35;
    if (ca != ua || cb != ub) {
        __red_deopt();
    }
    return zend_box_long(ua * ub);
}

long zend_lt(long a, long b) {
    return (zend_to_long_or_deopt(a) < zend_to_long_or_deopt(b)) ? 3L : 2L;
}

long zend_le(long a, long b) {
    return (zend_to_long_or_deopt(a) <= zend_to_long_or_deopt(b)) ? 3L : 2L;
}

long zend_gt(long a, long b) {
    return (zend_to_long_or_deopt(a) > zend_to_long_or_deopt(b)) ? 3L : 2L;
}

long zend_ge(long a, long b) {
    return (zend_to_long_or_deopt(a) >= zend_to_long_or_deopt(b)) ? 3L : 2L;
}

long zend_eq(long a, long b) {
    return (zend_to_long_or_deopt(a) == zend_to_long_or_deopt(b)) ? 3L : 2L;
}

long zend_neq(long a, long b) {
    return (zend_to_long_or_deopt(a) != zend_to_long_or_deopt(b)) ? 3L : 2L;
}
