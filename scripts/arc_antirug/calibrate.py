from dataclasses import dataclass
from typing import Union

import numpy as np
import numpy.typing as npt
from sklearn.isotonic import IsotonicRegression
from sklearn.linear_model import LogisticRegression

FloatArray = npt.NDArray[np.float64]
PROBABILITY_FLOOR = 1e-5


def sigmoid(values: FloatArray) -> FloatArray:
    return 1.0 / (1.0 + np.exp(-np.clip(values, -60.0, 60.0)))


@dataclass(frozen=True)
class Platt:
    slope: float
    intercept: float

    def apply(self, margin: FloatArray) -> FloatArray:
        return sigmoid(self.slope * margin + self.intercept)


@dataclass(frozen=True)
class IsotonicSteps:
    edges: FloatArray
    values: FloatArray

    def apply(self, margin: FloatArray) -> FloatArray:
        return self.values[np.searchsorted(self.edges, margin.astype(np.float32), side="left")]


Calibrator = Union[Platt, IsotonicSteps]


def floor_float32(value: float) -> float:
    limit = float(np.finfo(np.float32).max)
    bounded = min(max(value, -limit), limit)
    rounded = np.float32(bounded)
    if float(rounded) > bounded:
        rounded = np.nextafter(rounded, np.float32(-np.inf))
    return float(rounded)


def fit_platt(margin: FloatArray, target: FloatArray) -> Platt:
    model = LogisticRegression(alpha=0.0, max_iter=1000)
    model.fit(margin.reshape(-1, 1), target)
    return Platt(float(model.coef_[0][0]), float(model.intercept_[0]))


def fit_isotonic(margin: FloatArray, target: FloatArray) -> IsotonicSteps:
    model = IsotonicRegression(y_min=PROBABILITY_FLOOR, y_max=1.0 - PROBABILITY_FLOOR, out_of_bounds="clip")
    order = np.argsort(margin, kind="stable")
    fitted = model.fit(margin, target).predict(margin[order])
    ranked = margin[order]
    change = np.flatnonzero(np.diff(fitted) > 0)
    edges = [floor_float32((ranked[i] + ranked[i + 1]) / 2) for i in change]
    return IsotonicSteps(np.asarray(edges, dtype=np.float64), np.append(fitted[change], fitted[-1]))


def brier(probability: FloatArray, target: FloatArray) -> float:
    return float(np.mean((probability - target) ** 2))


def select_calibrator(margin: FloatArray, target: FloatArray, when: FloatArray) -> Calibrator:
    middle = float(np.median(when))
    early, late = when < middle, when >= middle
    platt = brier(fit_platt(margin[early], target[early]).apply(margin[late]), target[late])
    isotonic = brier(fit_isotonic(margin[early], target[early]).apply(margin[late]), target[late])
    return fit_isotonic(margin, target) if isotonic < platt else fit_platt(margin, target)
