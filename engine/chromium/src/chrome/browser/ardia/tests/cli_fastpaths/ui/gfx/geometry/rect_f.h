#pragma once
#include <algorithm>
#include <cmath>

namespace gfx {

class Vector2dF {
 public:
  Vector2dF() = default;
  Vector2dF(float x, float y) : x_(x), y_(y) {}
  float x() const { return x_; }
  float y() const { return y_; }
  void set_x(float x) { x_ = x; }
  void set_y(float y) { y_ = y; }
  float Length() const { return std::hypot(x_, y_); }
 private:
  float x_ = 0.0f;
  float y_ = 0.0f;
};

class PointF {
 public:
  PointF() = default;
  PointF(float x, float y) : x_(x), y_(y) {}
  float x() const { return x_; }
  float y() const { return y_; }
  Vector2dF operator-(const PointF& o) const { return Vector2dF(x_ - o.x_, y_ - o.y_); }
 private:
  float x_ = 0.0f;
  float y_ = 0.0f;
};

class Size {
 public:
  Size() = default;
  Size(int w, int h) : w_(w), h_(h) {}
  int width() const { return w_; }
  int height() const { return h_; }
  bool IsEmpty() const { return w_ <= 0 || h_ <= 0; }
  void SetToMax(const Size& o) {
    if (o.w_ > w_) w_ = o.w_;
    if (o.h_ > h_) h_ = o.h_;
  }
 private:
  int w_ = 0;
  int h_ = 0;
};

class SizeF {
 public:
  SizeF() = default;
  SizeF(float w, float h) : w_(w), h_(h) {}
  explicit SizeF(const Size& s)
      : w_(static_cast<float>(s.width())), h_(static_cast<float>(s.height())) {}
  float width() const { return w_; }
  float height() const { return h_; }
  bool IsEmpty() const { return w_ <= 0.0f || h_ <= 0.0f; }
 private:
  float w_ = 0.0f;
  float h_ = 0.0f;
};

class Rect {
 public:
  Rect() = default;
  Rect(int x, int y, int w, int h) : x_(x), y_(y), w_(w), h_(h) {}
  explicit Rect(const Size& s) : x_(0), y_(0), w_(s.width()), h_(s.height()) {}
  int x() const { return x_; }
  int y() const { return y_; }
  int width() const { return w_; }
  int height() const { return h_; }
  Size size() const { return Size(w_, h_); }
  bool IsEmpty() const { return w_ <= 0 || h_ <= 0; }
  void Intersect(const Rect& o) {
    int l = std::max(x_, o.x_);
    int t = std::max(y_, o.y_);
    int r = std::min(x_ + w_, o.x_ + o.w_);
    int b = std::min(y_ + h_, o.y_ + o.h_);
    if (r <= l || b <= t) {
      x_ = y_ = w_ = h_ = 0;
    } else {
      x_ = l;
      y_ = t;
      w_ = r - l;
      h_ = b - t;
    }
  }
 private:
  int x_ = 0;
  int y_ = 0;
  int w_ = 0;
  int h_ = 0;
};

class RectF {
 public:
  RectF() = default;
  RectF(float x, float y, float w, float h) : x_(x), y_(y), w_(w), h_(h) {}
  explicit RectF(const SizeF& s) : x_(0.0f), y_(0.0f), w_(s.width()), h_(s.height()) {}
  float x() const { return x_; }
  float y() const { return y_; }
  float width() const { return w_; }
  float height() const { return h_; }
  PointF origin() const { return PointF(x_, y_); }
  SizeF size() const { return SizeF(w_, h_); }
  bool IsEmpty() const { return w_ <= 0.0f || h_ <= 0.0f; }
  PointF CenterPoint() const { return PointF(x_ + w_ * 0.5f, y_ + h_ * 0.5f); }
  void Offset(float dx, float dy) { x_ += dx; y_ += dy; }
  void Offset(const Vector2dF& v) { x_ += v.x(); y_ += v.y(); }
  void Scale(float s) { x_ *= s; y_ *= s; w_ *= s; h_ *= s; }
  void Intersect(const RectF& o) {
    float l = std::max(x_, o.x_);
    float t = std::max(y_, o.y_);
    float r = std::min(x_ + w_, o.x_ + o.w_);
    float b = std::min(y_ + h_, o.y_ + o.h_);
    if (r <= l || b <= t) { x_ = y_ = w_ = h_ = 0.0f; }
    else { x_ = l; y_ = t; w_ = r - l; h_ = b - t; }
  }
  void Union(const RectF& o) {
    if (o.IsEmpty()) return;
    if (IsEmpty()) { *this = o; return; }
    float l = std::min(x_, o.x_);
    float t = std::min(y_, o.y_);
    float r = std::max(x_ + w_, o.x_ + o.w_);
    float b = std::max(y_ + h_, o.y_ + o.h_);
    x_ = l; y_ = t; w_ = r - l; h_ = b - t;
  }
 private:
  float x_ = 0.0f;
  float y_ = 0.0f;
  float w_ = 0.0f;
  float h_ = 0.0f;
};

inline SizeF ScaleSize(const SizeF& s, double factor) {
  return SizeF(static_cast<float>(s.width() * factor),
               static_cast<float>(s.height() * factor));
}

inline Size ToCeiledSize(const SizeF& s) {
  return Size(static_cast<int>(std::ceil(s.width())),
              static_cast<int>(std::ceil(s.height())));
}

inline Size ToFlooredSize(const SizeF& s) {
  return Size(static_cast<int>(std::floor(s.width())),
              static_cast<int>(std::floor(s.height())));
}

inline Rect ToEnclosingRect(const RectF& r) {
  int l = static_cast<int>(std::floor(r.x()));
  int t = static_cast<int>(std::floor(r.y()));
  int ri = static_cast<int>(std::ceil(r.x() + r.width()));
  int b = static_cast<int>(std::ceil(r.y() + r.height()));
  return Rect(l, t, std::max(0, ri - l), std::max(0, b - t));
}

}
