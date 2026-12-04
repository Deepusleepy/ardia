#pragma once
#include <utility>
#include <variant>

namespace base {

template <typename T>
class ok {
 public:
  explicit ok(T v) : v_(std::move(v)) {}
  T& value() & { return v_; }
  const T& value() const& { return v_; }
  T&& value() && { return std::move(v_); }
 private:
  T v_;
};

template <typename E>
class unexpected {
 public:
  explicit unexpected(E e) : e_(std::move(e)) {}
  E& error() & { return e_; }
  const E& error() const& { return e_; }
  E&& error() && { return std::move(e_); }
 private:
  E e_;
};

template <typename T, typename E>
class expected {
 public:
  expected(T v) : data_(std::move(v)) {}
  template <typename U>
  expected(ok<U> v) : data_(T(std::move(v).value())) {}
  expected(unexpected<E> e) : data_(std::move(e)) {}
  template <typename U>
  expected(unexpected<U> e) : data_(unexpected<E>(E(std::move(e).error()))) {}
  bool has_value() const { return data_.index() == 0; }
  explicit operator bool() const { return has_value(); }
  T& value() & { return std::get<0>(data_); }
  const T& value() const& { return std::get<0>(data_); }
  T* operator->() { return &value(); }
  const T* operator->() const { return &value(); }
  T& operator*() { return value(); }
  const T& operator*() const { return value(); }
  E& error() & { return std::get<1>(data_).error(); }
  const E& error() const& { return std::get<1>(data_).error(); }
 private:
  std::variant<T, unexpected<E>> data_;
};

}
