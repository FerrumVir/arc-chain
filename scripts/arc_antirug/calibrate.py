from dataclasses import dataclass

import numpy as np
import numpy.typing as npt
from sklearn.linear_model import LogisticRegression

FloatArray = npt.NDArray[np.float64]


def sigmoid(values: FloatArray) -> FloatArray:
    return 1.0 / (1.0 + np.exp(-np.clip(values, -60.0, 60.0)))


@dataclass(frozen=True)
class Platt:
    slope: float
    intercept: float

    def apply(self, margin: FloatArray) -> FloatArray:
        return sigmoid(self.slope * margin + self.intercept)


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


def quantile_shift(predicted: FloatArray, observed: FloatArray, alpha: float) -> float:
    return float(np.quantile(observed - predicted, alpha, method="higher"))
