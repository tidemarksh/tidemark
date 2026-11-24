/* Functions whose translations tests/golden.rs pins, for every instruction set (see there): loops, a switch with a
 * jump table, calls, division, shifts and flags, memory, string-like loops, floating point and vectors. Built by
 * build.sh, once per instruction set. */
typedef unsigned long u64;
typedef long i64;
typedef unsigned int u32;

u64 sum(const u64 *a, u64 n) {
	u64 s = 0;
	for (u64 i = 0; i < n; i++)
		s += a[i];
	return s;
}

int classify(int x) {
	switch (x) {
	case 0: return 11;
	case 1: return 23;
	case 2: return 37;
	case 3: return 41;
	case 4: return 59;
	case 5: return 61;
	case 6: return 73;
	case 7: return 89;
	default: return -1;
	}
}

u64 helper(u64 x);

u64 dispatch(int op, u64 a, u64 b) {
	switch (op) {
	case 0: return a + b;
	case 1: return a - b;
	case 2: return a * b;
	case 3: return helper(a) ^ b;
	case 4: return a << (b & 63);
	case 5: return a >> (b & 63);
	case 6: return a / (b | 1);
	case 7: return helper(b) + a;
	case 8: return a & b;
	case 9: return a | ~b;
	default: return 0;
	}
}

u64 calls(u64 x) {
	u64 r = helper(x) + helper(x + 1);
	return r * 3 + helper(r);
}

i64 divide(i64 a, i64 b, u64 c, u64 d) {
	return a / b + (i64)(c % d) + (a >> 3) - (i64)(c >> (d & 63));
}

u32 bits(u32 x, u32 y) {
	u32 r = 0;
	while (x) {
		r += __builtin_popcount(x & y) + (x < y);
		x &= x - 1;
		y = (y << 1) | (y >> 31);
	}
	return r;
}

void copy(char *d, const char *s, u64 n) {
	while (n--)
		*d++ = *s++;
}

u64 strlen_(const char *s) {
	const char *p = s;
	while (*p)
		p++;
	return p - s;
}

double poly(double x, const double *c, int n) {
	double r = 0;
	for (int i = n - 1; i >= 0; i--)
		r = r * x + c[i];
	return r;
}

void addv(float *a, const float *b, int n) {
	for (int i = 0; i < n; i++)
		a[i] += b[i] * 2.0f;
}

u64 helper(u64 x) {
	return x * 0x9e3779b97f4a7c15ul >> 7;
}
